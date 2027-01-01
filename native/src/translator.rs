//! A64 解码、基本块 IR 与解释执行语义。
//!
//! 本阶段实现 A64 子集解码、IR 与解释 fallback。ARM64 主机优先将可支持的
//! IR 基本块逐指令降低为宿主 A64 机器码；访存、系统寄存器和单 vCPU
//! exclusive monitor 通过窄语义 helper 执行。未覆盖编码显式报错并可回退解释器。

use std::collections::HashMap;
use std::sync::atomic::{fence, Ordering};

pub const PL011_BASE: u64 = 0x0900_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysException {
    Svc(u16),
    Hvc(u16),
    Smc(u16),
    Brk(u16),
    Hlt(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    AddSubImm { sf: bool, sub: bool, set_flags: bool, rd: u8, rn: u8, imm: u64 },
    AddSubReg { sf: bool, sub: bool, set_flags: bool, rd: u8, rn: u8, rm: u8, shift: u8, amount: u8 },
    LogicalReg { sf: bool, opc: u8, invert_rm: bool, rd: u8, rn: u8, rm: u8, shift: u8, amount: u8 },
    LogicalImm { sf: bool, opc: u8, rd: u8, rn: u8, mask: u64 },
    MoveWide { sf: bool, kind: u8, rd: u8, imm: u16, shift: u8 },
    LoadImm { rd: u8, value: u64 },
    Adr { page: bool, rd: u8, offset: i64 },
    Branch { offset: i64, link: bool },
    BranchCond { offset: i64, cond: u8 },
    CompareBranch { sf: bool, nonzero: bool, rt: u8, offset: i64 },
    TestBranch { nonzero: bool, rt: u8, bit: u8, offset: i64 },
    LoadStoreUnsigned { size: u8, load: bool, rt: u8, rn: u8, offset: u64 },
    LoadStoreUnscaled { size: u8, load: bool, rt: u8, rn: u8, offset: i64, mode: u8 },
    BranchReg { kind: u8, rn: u8 },
    SystemReg { read: bool, rt: u8, key: u16 },
    /// 标量 IEEE-754 S/D 运算：FADD/FSUB/FMUL/FDIV（不是 NEON 全指令集）。
    FpArithmetic { precision: u8, kind: u8, rd: u8, rn: u8, rm: u8 },
    /// 受支持的 AdvSIMD 指令原始编码。kind: 0=向量运算，1=GPR→向量，
    /// 2=向量→GPR，3=Q 单寄存器 LDR/STR，4=Q=1 无 post-index 的 LD1/2/3/4 与 ST1/2/3/4。
    AdvSimd { word: u32, kind: u8 },
    /// LDXR/LDAXR：单 vCPU exclusive monitor。
    ExclusiveLoad { acquire: bool, size: u8, rt: u8, rn: u8 },
    /// STXR/STLXR：单 vCPU exclusive monitor。
    ExclusiveStore { release: bool, size: u8, rs: u8, rt: u8, rn: u8 },
    /// LSE 原子读改写（LDADD/CLR/EOR/SET/SMAX/SMIN/UMAX/UMIN/SWP）。
    AtomicRmw { acquire: bool, release: bool, size: u8, kind: u8, rs: u8, rt: u8, rn: u8 },
    /// LSE Compare-And-Swap。Rs 为比较值并被旧内存值覆盖，Rt 为待写入值。
    AtomicCas { acquire: bool, release: bool, size: u8, rs: u8, rt: u8, rn: u8 },
    Exception(SysException),
    ExceptionReturn,
    /// Supported EL1 stage-1 TLB maintenance instructions (VMALLE1/IS, ASIDE1/IS, VAE1/IS, ALLE1/IS).
    TlbInvalidate { kind: u8, rt: u8 },
    Barrier { kind: u8, option: u8 },
    Hint { kind: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedInstruction {
    pub pc: u64,
    pub word: u32,
    pub op: Operation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    pub pc: u64,
    pub word: u32,
    pub class: &'static str,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "A64 decode error at {:#x}: word={:#010x}, class={}", self.pc, self.word, self.class)
    }
}

impl std::error::Error for DecodeError {}

#[derive(Debug, Clone)]
pub struct TranslationBlock {
    pub guest_start: u64,
    pub instructions: Vec<DecodedInstruction>,
    /// 若块以无条件直接 B/BL 结束，记录静态后继块地址。
    pub direct_link_target: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    OutOfBounds { address: u64, size: usize },
    InvalidAccessSize(usize),
}

impl std::fmt::Display for MemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutOfBounds { address, size } => write!(f, "guest memory access out of bounds: {address:#x} ({size} bytes)"),
            Self::InvalidAccessSize(size) => write!(f, "unsupported memory access size: {size}"),
        }
    }
}

impl std::error::Error for MemoryError {}

/// 简单连续 guest RAM。写入递增 generation，并对已翻译的 4 KiB 代码页进行软件 SMC 跟踪。
#[derive(Debug, Clone)]
pub struct GuestMemory {
    pub base: u64,
    bytes: Vec<u8>,
    pub generation: u64,
    /// 已翻译代码页的 4 KiB 软件写保护集合。
    protected_code_pages: std::collections::HashSet<u64>,
    /// 自上次读取后被写入的受保护代码页。
    invalidated_code_pages: std::collections::HashSet<u64>,
}

impl GuestMemory {
    pub fn new(base: u64, size: usize) -> Self {
        Self {
            base, bytes: vec![0; size], generation: 0,
            protected_code_pages: std::collections::HashSet::new(),
            invalidated_code_pages: std::collections::HashSet::new(),
        }
    }

    pub fn len(&self) -> usize { self.bytes.len() }
    pub fn is_empty(&self) -> bool { self.bytes.is_empty() }

    fn range(&self, address: u64, size: usize) -> Result<std::ops::Range<usize>, MemoryError> {
        let start = address.checked_sub(self.base).ok_or(MemoryError::OutOfBounds { address, size })?;
        let start = usize::try_from(start).map_err(|_| MemoryError::OutOfBounds { address, size })?;
        let end = start.checked_add(size).ok_or(MemoryError::OutOfBounds { address, size })?;
        if end > self.bytes.len() { return Err(MemoryError::OutOfBounds { address, size }); }
        Ok(start..end)
    }

    pub fn load(&self, address: u64, size: usize) -> Result<u64, MemoryError> {
        if !matches!(size, 1 | 2 | 4 | 8) { return Err(MemoryError::InvalidAccessSize(size)); }
        let range = self.range(address, size)?;
        let mut value = 0u64;
        for (index, byte) in self.bytes[range].iter().enumerate() { value |= (*byte as u64) << (index * 8); }
        Ok(value)
    }

    pub fn store(&mut self, address: u64, size: usize, value: u64) -> Result<(), MemoryError> {
        if !matches!(size, 1 | 2 | 4 | 8) { return Err(MemoryError::InvalidAccessSize(size)); }
        let range = self.range(address, size)?;
        for index in 0..size {
            self.bytes[range.start + index] = (value >> (index * 8)) as u8;
        }
        self.generation = self.generation.wrapping_add(1);
        self.note_write_pages(address, size);
        Ok(())
    }

    /// 存储 128 位向量数据。字节序采用 ARM64 little-endian guest 约定。
    pub fn load_u128(&self, address: u64) -> Result<u128, MemoryError> {
        let range = self.range(address, 16)?;
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&self.bytes[range]);
        Ok(u128::from_le_bytes(bytes))
    }

    pub fn store_u128(&mut self, address: u64, value: u128) -> Result<(), MemoryError> {
        let range = self.range(address, 16)?;
        self.bytes[range.clone()].copy_from_slice(&value.to_le_bytes());
        self.generation = self.generation.wrapping_add(1);
        self.note_write_pages(address, 16);
        Ok(())
    }

    /// 标记一页 guest code 已被翻译。当前使用软件写检查，不声称是真正的宿主页保护。
    pub fn protect_code_page(&mut self, guest_page: u64) {
        self.protected_code_pages.insert(guest_page & !0xFFF);
    }

    pub fn unprotect_code_page(&mut self, guest_page: u64) {
        self.protected_code_pages.remove(&(guest_page & !0xFFF));
    }

    pub fn take_invalidated_code_pages(&mut self) -> Vec<u64> {
        let mut pages: Vec<u64> = self.invalidated_code_pages.drain().collect();
        pages.sort_unstable();
        pages
    }

    /// 显式使一个 guest 代码页失效（按 4 KiB 对齐）。
    pub fn invalidate_code_page(&mut self, guest_address: u64) {
        let page = guest_address & !0xFFF;
        if self.protected_code_pages.contains(&page) {
            self.invalidated_code_pages.insert(page);
        }
    }

    /// 使覆盖 [start, start + length) 的所有代码页失效；溢出时安全截断到地址空间上限。
    pub fn invalidate_code_range(&mut self, start: u64, length: usize) {
        if length == 0 { return; }
        let first = start & !0xFFF;
        let last_address = start.saturating_add(length.saturating_sub(1) as u64);
        let last = last_address & !0xFFF;
        let mut page = first;
        loop {
            self.invalidate_code_page(page);
            if page == last || page > u64::MAX - 0x1000 { break; }
            page += 0x1000;
        }
    }

    /// 使全部当前受保护的 guest 代码页失效。
    pub fn invalidate_all_code_pages(&mut self) {
        self.invalidated_code_pages.extend(self.protected_code_pages.iter().copied());
    }

    fn note_write_pages(&mut self, address: u64, size: usize) {
        if size == 0 { return; }
        let first = address & !0xFFF;
        let last = address.saturating_add(size.saturating_sub(1) as u64) & !0xFFF;
        let mut page = first;
        loop {
            if self.protected_code_pages.contains(&page) {
                self.invalidated_code_pages.insert(page);
            }
            if page == last { break; }
            page = page.saturating_add(0x1000);
            if page == u64::MAX & !0xFFF { break; }
        }
    }

    pub fn load_u32(&self, address: u64) -> Result<u32, MemoryError> { Ok(self.load(address, 4)? as u32) }

    pub fn load_bytes(&self, address: u64, length: usize) -> Result<&[u8], MemoryError> {
        let range = self.range(address, length)?;
        Ok(&self.bytes[range])
    }

    pub fn load_bytes_mut(&mut self, address: u64, length: usize) -> Result<&mut [u8], MemoryError> {
        let range = self.range(address, length)?;
        self.generation = self.generation.wrapping_add(1);
        self.note_write_pages(address, length);
        Ok(&mut self.bytes[range])
    }

    /// 取得 guest RAM 的暫时宿主指针，供生成的原生向量访存指令使用。
    /// 指针只在当前 native TB 调用期间有效；GuestMemory 不允许在此期间扩容。
    pub fn host_pointer(&mut self, address: u64, length: usize, write: bool) -> Result<*mut u8, MemoryError> {
        let range = self.range(address, length)?;
        if write {
            self.generation = self.generation.wrapping_add(1);
            self.note_write_pages(address, length);
        }
        // 只返回已经完成边界检查的范围；调用端不会保存该指针到 TB 之外。
        Ok(unsafe { self.bytes.as_mut_ptr().add(range.start) })
    }
}

#[derive(Debug, Default, Clone)]
pub struct Pl011 {
    pub output: Vec<u8>,
}

impl Pl011 {
    pub fn write(&mut self, address: u64, _size: usize, value: u64) -> bool {
        if !(PL011_BASE..PL011_BASE + 0x1000).contains(&address) { return false; }
        let offset = address - PL011_BASE;
        if offset == 0 { self.output.push(value as u8); }
        true
    }

    pub fn read(&self, address: u64, _size: usize) -> Option<u64> {
        if !(PL011_BASE..PL011_BASE + 0x1000).contains(&address) { return None; }
        let offset = address - PL011_BASE;
        match offset {
            0x018 => Some(0x90), // FR：TX FIFO empty + RX FIFO empty
            0x02c => Some(0x0000_0011), // 8-bit UART，FIFO enable
            _ => Some(0),
        }
    }
}

#[derive(Debug, Clone)]
#[repr(C, align(16))]
pub struct CpuState {
    pub x: [u64; 31],
    /// 将后续 V bank 起始地址补齐到 16 字节，确保 native LDR/STR Q 不依赖非对齐访问。
    _vector_alignment_pad: u64,
    /// V0-V31；每项 128 位。Native lowering 将其映射到 host Q0-Q31 并在 TB 边界落盘。
    pub v: [[u64; 2]; 32],
    pub sp: u64,
    pub pc: u64,
    /// NZCV 存在 bit[31:28]，与 AArch64 PSTATE 标志位布局一致。
    pub nzcv: u32,
    pub halted: bool,
    pub instruction_count: u64,
    /// native TB 直链计数，供基准和诊断读取。
    pub native_chain_count: u64,
    /// BLR/BR/RET 动态查表命中的次数，便于与静态 B/BL 链接区分。
    pub native_indirect_chain_count: u64,
    /// 防止 native TB chaining 形成无限循环而无法回到宿主。
    pub instruction_budget: u64,
    /// Native indirect-dispatch table pointer; zero disables BLR/RET direct chaining.
    pub native_dispatch_table: u64,
    pub exclusive_address: u64,
    pub exclusive_generation: u64,
    pub exclusive_valid: bool,
    pub sysregs: HashMap<u16, u64>,
    pub last_exception: Option<SysException>,
}

impl Default for CpuState {
    fn default() -> Self {
        Self {
            x: [0; 31], _vector_alignment_pad: 0, v: [[0; 2]; 32], sp: 0, pc: 0, nzcv: 0, halted: false,
            instruction_count: 0, native_chain_count: 0, native_indirect_chain_count: 0, instruction_budget: u64::MAX, native_dispatch_table: 0, exclusive_address: 0, exclusive_generation: 0,
            exclusive_valid: false, sysregs: HashMap::new(), last_exception: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecuteError {
    Memory { pc: u64, source: MemoryError },
    UnsupportedSystemRegister { pc: u64, key: u16 },
    GuestException { pc: u64, exception: SysException },
    InvalidInstructionState { pc: u64 },
}

impl std::fmt::Display for ExecuteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory { pc, source } => write!(f, "guest memory fault at PC {pc:#x}: {source}"),
            Self::UnsupportedSystemRegister { pc, key } => write!(f, "unsupported system register {key:#x} at {pc:#x}"),
            Self::GuestException { pc, exception } => write!(f, "guest exception at {pc:#x}: {exception:?}"),
            Self::InvalidInstructionState { pc } => write!(f, "invalid guest instruction state at {pc:#x}"),
        }
    }
}

impl std::error::Error for ExecuteError {}

/// 解码当前实现的 A64 标量整数/FP、AdvSIMD 白名单、控制流、部分系统寄存器、exclusive、LSE、屏障和部分 Load/Store。
/// 未进入 AdvSIMD 白名单的 SIMD/FP 编码、完整寄存器偏移寻址与特权异常交付仍明确报告不支持。
pub fn decode_a64(pc: u64, word: u32) -> Result<DecodedInstruction, DecodeError> {
    let op = if word == 0xD503201F {
        Operation::Hint { kind: 0 } // NOP
    } else if word == 0xD503205F {
        Operation::Hint { kind: 1 } // WFE
    } else if word == 0xD503207F {
        Operation::Hint { kind: 2 } // WFI
    } else if word == 0xD503209F {
        Operation::Hint { kind: 3 } // SEV
    } else if word == 0xD50320BF {
        Operation::Hint { kind: 4 } // SEVL
    } else if word & 0xFFFF_F0FF == 0xD503_30BF {
        Operation::Barrier { kind: 0, option: ((word >> 8) & 0xF) as u8 } // DMB
    } else if word & 0xFFFF_F0FF == 0xD503_309F {
        Operation::Barrier { kind: 1, option: ((word >> 8) & 0xF) as u8 } // DSB
    } else if word & 0xFFFF_F0FF == 0xD503_30DF {
        Operation::Barrier { kind: 2, option: ((word >> 8) & 0xF) as u8 } // ISB
    } else if word & 0xFFE0_001F == 0xD400_0001 {
        Operation::Exception(SysException::Svc(((word >> 5) & 0xFFFF) as u16))
    } else if word & 0xFFE0_001F == 0xD400_0002 {
        Operation::Exception(SysException::Hvc(((word >> 5) & 0xFFFF) as u16))
    } else if word & 0xFFE0_001F == 0xD400_0003 {
        Operation::Exception(SysException::Smc(((word >> 5) & 0xFFFF) as u16))
    } else if word & 0xFFE0_001F == 0xD420_0000 {
        Operation::Exception(SysException::Brk(((word >> 5) & 0xFFFF) as u16))
    } else if word & 0xFFE0_001F == 0xD440_0000 {
        Operation::Exception(SysException::Hlt(((word >> 5) & 0xFFFF) as u16))
    } else if word == 0xD69F_03E0 {
        Operation::ExceptionReturn // ERET
    } else if word == 0xD508_871F {
        Operation::TlbInvalidate { kind: 0, rt: 31 } // TLBI VMALLE1
    } else if word == 0xD508_831F {
        Operation::TlbInvalidate { kind: 1, rt: 31 } // TLBI VMALLE1IS
    } else if word == 0xD50C_879F {
        Operation::TlbInvalidate { kind: 6, rt: 31 } // TLBI ALLE1
    } else if word == 0xD50C_839F {
        Operation::TlbInvalidate { kind: 7, rt: 31 } // TLBI ALLE1IS
    } else if word & 0xFFFF_FFE0 == 0xD508_8740 {
        Operation::TlbInvalidate { kind: 2, rt: (word & 31) as u8 } // TLBI ASIDE1, Xt
    } else if word & 0xFFFF_FFE0 == 0xD508_8340 {
        Operation::TlbInvalidate { kind: 3, rt: (word & 31) as u8 } // TLBI ASIDE1IS, Xt
    } else if word & 0xFFFF_FFE0 == 0xD508_8720 {
        Operation::TlbInvalidate { kind: 4, rt: (word & 31) as u8 } // TLBI VAE1, Xt
    } else if word & 0xFFFF_FFE0 == 0xD508_8320 {
        Operation::TlbInvalidate { kind: 5, rt: (word & 31) as u8 } // TLBI VAE1IS, Xt
    } else if word & 0xFFFF_FC1F == 0xD65F_0000 {
        Operation::BranchReg { kind: 0, rn: ((word >> 5) & 31) as u8 } // RET
    } else if word & 0xFFFF_FC1F == 0xD61F_0000 {
        Operation::BranchReg { kind: 1, rn: ((word >> 5) & 31) as u8 } // BR
    } else if word & 0xFFFF_FC1F == 0xD63F_0000 {
        Operation::BranchReg { kind: 2, rn: ((word >> 5) & 31) as u8 } // BLR
    } else if word & 0x1F00_0000 == 0x1100_0000 {
        let sf = word >> 31 != 0;
        let sub = (word >> 30) & 1 != 0;
        let set_flags = (word >> 29) & 1 != 0;
        let shift = if (word >> 22) & 1 != 0 { 12 } else { 0 };
        let imm = (((word >> 10) & 0xFFF) as u64) << shift;
        Operation::AddSubImm { sf, sub, set_flags, rd: (word & 31) as u8, rn: ((word >> 5) & 31) as u8, imm }
    } else if word & 0x1F20_0000 == 0x0B00_0000 {
        let shift = ((word >> 22) & 3) as u8;
        let amount = ((word >> 10) & 0x3F) as u8;
        let sf = word >> 31 != 0;
        if shift == 3 || (!sf && amount >= 32) {
            return Err(DecodeError { pc, word, class: "reserved ADD/SUB shifted-register shift" });
        }
        Operation::AddSubReg {
            sf, sub: (word >> 30) & 1 != 0, set_flags: (word >> 29) & 1 != 0,
            rd: (word & 31) as u8, rn: ((word >> 5) & 31) as u8, rm: ((word >> 16) & 31) as u8, shift, amount,
        }
    } else if word & 0x1F00_0000 == 0x0A00_0000 {
        let sf = word >> 31 != 0;
        let shift = ((word >> 22) & 3) as u8;
        let amount = ((word >> 10) & 0x3F) as u8;
        if !sf && amount >= 32 {
            return Err(DecodeError { pc, word, class: "32-bit logical shift amount >= 32" });
        }
        Operation::LogicalReg {
            sf, opc: ((word >> 29) & 3) as u8, invert_rm: (word >> 21) & 1 != 0,
            rd: (word & 31) as u8, rn: ((word >> 5) & 31) as u8, rm: ((word >> 16) & 31) as u8,
            shift, amount,
        }
    } else if word & 0x1F80_0000 == 0x1200_0000 {
        let sf = word >> 31 != 0;
        let n = ((word >> 22) & 1) as u8;
        let immr = ((word >> 16) & 0x3F) as u8;
        let imms = ((word >> 10) & 0x3F) as u8;
        let mask = decode_logical_immediate(sf, n, immr, imms)
            .ok_or(DecodeError { pc, word, class: "invalid logical bitmask immediate" })?;
        Operation::LogicalImm { sf, opc: ((word >> 29) & 3) as u8, rd: (word & 31) as u8, rn: ((word >> 5) & 31) as u8, mask }
    } else if word & 0x1F80_0000 == 0x1280_0000 {
        let kind = ((word >> 29) & 3) as u8;
        if kind == 1 { return Err(DecodeError { pc, word, class: "reserved move-wide encoding" }); }
        let shift = (((word >> 21) & 3) * 16) as u8;
        let sf = word >> 31 != 0;
        if !sf && shift >= 32 { return Err(DecodeError { pc, word, class: "32-bit move-wide shift >= 32" }); }
        Operation::MoveWide { sf, kind, rd: (word & 31) as u8, imm: ((word >> 5) & 0xFFFF) as u16, shift }
    } else if word & 0x1F00_0000 == 0x1000_0000 {
        let immlo = ((word >> 29) & 3) as u32;
        let immhi = ((word >> 5) & 0x7_FFFF) as u32;
        let offset = sign_extend(((immhi << 2) | immlo) as u64, 21);
        Operation::Adr { page: word >> 31 != 0, rd: (word & 31) as u8, offset }
    } else if word & 0x7C00_0000 == 0x1400_0000 {
        let offset = sign_extend((word & 0x03FF_FFFF) as u64, 26) << 2;
        Operation::Branch { offset, link: word >> 31 != 0 }
    } else if word & 0xFF00_0010 == 0x5400_0000 {
        let cond = (word & 0xF) as u8;
        if cond == 15 { return Err(DecodeError { pc, word, class: "reserved B.cond condition 0b1111" }); }
        let offset = sign_extend(((word >> 5) & 0x7_FFFF) as u64, 19) << 2;
        Operation::BranchCond { offset, cond }
    } else if word & 0x7E00_0000 == 0x3400_0000 {
        let offset = sign_extend(((word >> 5) & 0x7_FFFF) as u64, 19) << 2;
        Operation::CompareBranch { sf: word >> 31 != 0, nonzero: (word >> 24) & 1 != 0, rt: (word & 31) as u8, offset }
    } else if word & 0x7E00_0000 == 0x3600_0000 {
        let bit = ((((word >> 31) & 1) << 5) | ((word >> 19) & 0x1F)) as u8;
        let offset = sign_extend(((word >> 5) & 0x3FFF) as u64, 14) << 2;
        Operation::TestBranch { nonzero: (word >> 24) & 1 != 0, rt: (word & 31) as u8, bit, offset }
    // 这些 exclusive 编码位于 load/store 编码空间内，必须先于普通 unscaled load/store 解码。
    } else if word & 0x3F7F_7C00 == 0x085F_7C00 {
        Operation::ExclusiveLoad {
            acquire: word & 0x0000_8000 != 0,
            size: (word >> 30) as u8,
            rt: (word & 31) as u8,
            rn: ((word >> 5) & 31) as u8,
        }
    } else if word & 0x3F20_7C00 == 0x0800_7C00 {
        Operation::ExclusiveStore {
            release: word & 0x0000_8000 != 0,
            size: (word >> 30) as u8,
            rs: ((word >> 16) & 31) as u8,
            rt: (word & 31) as u8,
            rn: ((word >> 5) & 31) as u8,
        }
    } else if matches!(word & 0xFF60_FC00,
        0x1E20_2800 | 0x1E60_2800 | 0x1E20_3800 | 0x1E60_3800 |
        0x1E20_0800 | 0x1E60_0800 | 0x1E20_1800 | 0x1E60_1800) {
        let masked = word & 0xFF60_FC00;
        let precision = if word & 0x0040_0000 != 0 { 64 } else { 32 };
        let kind = match masked {
            0x1E20_2800 | 0x1E60_2800 => 0, // FADD
            0x1E20_3800 | 0x1E60_3800 => 1, // FSUB
            0x1E20_0800 | 0x1E60_0800 => 2, // FMUL
            0x1E20_1800 | 0x1E60_1800 => 3, // FDIV
            _ => unreachable!(),
        };
        Operation::FpArithmetic {
            precision, kind,
            rd: (word & 31) as u8,
            rn: ((word >> 5) & 31) as u8,
            rm: ((word >> 16) & 31) as u8,
        }
    } else if word & 0x3B00_0000 == 0x3900_0000 && (word >> 26) & 1 == 0 {
        let size = ((word >> 30) & 3) as u8;
        let opc = ((word >> 22) & 3) as u8;
        if opc > 1 { return Err(DecodeError { pc, word, class: "signed/PRFM unsigned-immediate load-store" }); }
        Operation::LoadStoreUnsigned {
            size, load: opc == 1, rt: (word & 31) as u8, rn: ((word >> 5) & 31) as u8,
            offset: (((word >> 10) & 0xFFF) as u64) << size,
        }
    } else if word & 0x3B20_0000 == 0x3800_0000 && (word >> 26) & 1 == 0 {
        let size = ((word >> 30) & 3) as u8;
        let opc = ((word >> 22) & 3) as u8;
        let mode = ((word >> 10) & 3) as u8;
        if opc > 1 || mode == 2 { return Err(DecodeError { pc, word, class: "unsupported unscaled/pre/post-index load-store variant" }); }
        Operation::LoadStoreUnscaled {
            size, load: opc == 1, rt: (word & 31) as u8, rn: ((word >> 5) & 31) as u8,
            offset: sign_extend(((word >> 12) & 0x1FF) as u64, 9), mode,
        }
    } else if word & 0xFFF0_0000 == 0xD530_0000 || word & 0xFFF0_0000 == 0xD510_0000 {
        let read = word & 0xFFF0_0000 == 0xD530_0000;
        let op0 = ((word >> 19) & 3) as u16;
        let op1 = ((word >> 16) & 7) as u16;
        let crn = ((word >> 12) & 15) as u16;
        let crm = ((word >> 8) & 15) as u16;
        let op2 = ((word >> 5) & 7) as u16;
        let key = (op0 << 14) | (op1 << 11) | (crn << 7) | (crm << 3) | op2;
        Operation::SystemReg { read, rt: (word & 31) as u8, key }
    } else if word & 0x3FA0_7C00 == 0x08A0_7C00 {
        // CAS/CASA/CASL/CASAL：order bits 为 [23:22]。
        Operation::AtomicCas {
            acquire: word & (1 << 23) != 0,
            release: word & (1 << 22) != 0,
            size: (word >> 30) as u8,
            rs: ((word >> 16) & 31) as u8,
            rt: (word & 31) as u8,
            rn: ((word >> 5) & 31) as u8,
        }
    } else if word & 0x3F20_0C00 == 0x3820_0000 {
        // LSE 原子读改写编码。kind 0..8 分别为 ADD/CLR/EOR/SET/SMAX/SMIN/UMAX/UMIN/SWP。
        let kind = ((word >> 12) & 0xF) as u8;
        if kind > 8 { return Err(DecodeError { pc, word, class: "reserved LSE atomic operation" }); }
        Operation::AtomicRmw {
            acquire: word & (1 << 23) != 0,
            release: word & (1 << 22) != 0,
            size: (word >> 30) as u8,
            kind,
            rs: ((word >> 16) & 31) as u8,
            rt: (word & 31) as u8,
            rn: ((word >> 5) & 31) as u8,
        }
    } else if let Some(kind) = supported_advsimd_kind(word) {
        Operation::AdvSimd { word, kind }
    } else if word & 0x0E00_0000 == 0x0E00_0000 && (word >> 26) & 1 != 0 {
        return Err(DecodeError { pc, word, class: "AdvSIMD/FP encoding outside native lowering whitelist" });
    } else {
        return Err(DecodeError { pc, word, class: "unknown or not-yet-implemented A64 encoding" });
    };

    Ok(DecodedInstruction { pc, word, op })
}

/// 只接受明确实现并有测试覆盖的 AdvSIMD 编码族；其他 SIMD 编码必须显式拒绝。
/// 返回 kind：0=向量运算、1=GPR 到向量、2=向量到 GPR、3=Q 单寄存器访存、4=LD1/ST1 2/4 Q 结构访存。
pub fn supported_advsimd_kind(word: u32) -> Option<u8> {
    // Q 单寄存器 unsigned-offset LDR/STR。
    let q_mem = word & 0xFFC0_0000;
    if q_mem == 0x3DC0_0000 || q_mem == 0x3D80_0000 { return Some(3); }

    // Advanced SIMD 结构化 LDn/STn：Q=1、无 post-index（Rm=0）。
    // opcode 7/A/6/2 对应 LD1 的 1/2/3/4 个寄存器；8/4/0 对应 LD2/3/4。
    let multi_structure = word & 0x3F00_0000 == 0x0C00_0000;
    let structure_opcode = ((word >> 12) & 0xF) as u8;
    if multi_structure && word & (1 << 30) != 0 && ((word >> 16) & 31) == 0
        && matches!(structure_opcode, 0x7 | 0xA | 0x6 | 0x2 | 0x8 | 0x4 | 0x0) {
        return Some(4);
    }

    // GPR→向量 DUP/INS。imm5 取 1/2/4/8，分别表示 B/H/S/D 源宽度。
    let copy_class = word & 0xBF20_FC00;
    let imm5 = ((word >> 16) & 0x1F) as u8;
    if copy_class == 0x0E00_0C00 && matches!(imm5, 1 | 2 | 4 | 8) { return Some(1); } // DUP Vd,Tn
    if copy_class == 0x0E00_1C00 && imm5 != 0 && imm5.trailing_zeros() <= 3 { return Some(1); } // INS Vd.lane,Tn
    // UMOV Wd/Xd,Vn.lane；最低置位位给出元素宽度，允许 B/H/S/D lane。
    if copy_class == 0x0E00_3C00 && imm5 != 0 && imm5.trailing_zeros() <= 3 { return Some(2); }

    // 直接执行的向量整数算术、比较、饱和、移位及跨元素操作。
    let integer = word & 0xBF20_FC00;
    if matches!(integer,
        0x0E20_8400 | 0x2E20_8400 | 0x0E20_9C00 | 0x2E20_8C00 |
        0x0E20_3400 | 0x0E20_3C00 | 0x0E20_0C00 | 0x2E20_0C00 |
        0x0E20_2C00 | 0x2E20_2C00 | 0x2E00_4000 | // EXT
        0x0E20_1800 | 0x2E20_0800 | 0x0E20_0800 | // REV16/32/64
        0x0E00_1800 | 0x0E00_2800 | 0x0E00_3800 |  // UZP1/TRN1/ZIP1
        0x0E00_5800 | 0x0E00_6800 | 0x0E00_7800 |  // UZP2/TRN2/ZIP2
        0x0E20_B800 | 0x0E20_A800 | 0x2E20_A800 | // ADDV / signed+unsigned MAXV/MINV
        0x0E20_C000 | 0x2E20_C000) { return Some(0); } // SMULL / UMULL

    // 向量 lane DUP 与向量 lane INS（不是 GPR↔向量形式）。
    let lane_copy = word & 0xBF20_FC00;
    if matches!(lane_copy, 0x0E00_0400 | 0x2E00_0400 | 0x2E00_1400 | 0x2E00_2400 | 0x2E00_4400) { return Some(0); }

    // TBL 单表 16-byte lookup。
    if integer == 0x0E00_0000 && word & (1 << 30) != 0 && word & (3 << 22) == 0 { return Some(0); }

    // 位逻辑类的 op 位与 lane-size 位重叠，单独匹配。
    let logical = word & 0xBFE0_FC00;
    if matches!(logical, 0x0E20_1C00 | 0x0EA0_1C00 | 0x2E20_1C00 | 0x0E60_1C00) { return Some(0); }

    // 向量 FP32/FP64 与基础 FP16 FADD/FSUB/FMUL/FDIV。
    let fp = word & 0xBF60_FC00;
    if matches!(fp, 0x0E20_D400 | 0x0EA0_D400 | 0x0E60_D400 | 0x0EE0_D400 |
                       0x2E20_DC00 | 0x2E60_DC00 | 0x2E20_FC00 | 0x2E60_FC00) { return Some(0); }
    let fp16 = word & 0xBF20_FC00; // 忽略 FP16 的 Q/类型选择位，但保留 add/sub/mul/div opcode
    if matches!(fp16, 0x0E00_1400 | 0x2E00_1C00 | 0x2E00_3C00) { return Some(0); }

    // SHL/SSHR/USHR immediate。
    let shift = word & 0xBF80_FC00;
    if matches!(shift, 0x0F00_5400 | 0x0F00_0400 | 0x2F00_0400) { return Some(0); }
    None
}

/// 判断是否为本白名单中的 FP16 向量运算；Android 主机必须具有 ASIMDHP。
pub fn is_advsimd_fp16(word: u32) -> bool {
    matches!(word & 0xBF20_FC00, 0x0E00_1400 | 0x2E00_1C00 | 0x2E00_3C00)
}

/// 按 ARM ARM DecodeBitMasks 的逻辑立即数规则生成复制位掩码。
/// 非法 N/imms 组合返回 None，避免把 reserved encoding 当作有效指令执行。
fn decode_logical_immediate(sf: bool, n: u8, immr: u8, imms: u8) -> Option<u64> {
    if !sf && n != 0 { return None; }
    let data_bits = if sf { 64u32 } else { 32u32 };
    let selector = ((n as u32) << 6) | ((! (imms as u32)) & 0x3F);
    if selector == 0 { return None; }
    let len = 31 - selector.leading_zeros();
    if len < 1 || len > 6 || (1u32 << len) > data_bits { return None; }
    let levels = (1u32 << len) - 1;
    let s = (imms as u32) & levels;
    let r = (immr as u32) & levels;
    if s == levels { return None; }
    let element_bits = 1u32 << len;
    let element_mask = if element_bits == 64 { u64::MAX } else { (1u64 << element_bits) - 1 };
    let ones = if s + 1 == 64 { u64::MAX } else { (1u64 << (s + 1)) - 1 };
    let rotated = if r == 0 { ones } else { (ones >> r) | (ones << (element_bits - r)) } & element_mask;
    let mut result = 0u64;
    let mut shift = 0u32;
    while shift < data_bits {
        result |= rotated << shift;
        shift += element_bits;
    }
    Some(result & if sf { u64::MAX } else { u32::MAX as u64 })
}

fn sign_extend(value: u64, bits: u8) -> i64 {
    let shift = 64 - bits as u32;
    ((value << shift) as i64) >> shift
}

/// 构建一个基本块，并在控制流边界处分割。简单常量传播会把可折叠的
/// MOVZ/MOVN/MOVK 和无标志 ADD/SUB immediate 合并为 LoadImm IR。
pub fn translate_block<F>(start_pc: u64, max_instructions: usize, mut fetch: F) -> Result<TranslationBlock, DecodeError>
where F: FnMut(u64) -> Result<u32, MemoryError> {
    let limit = max_instructions.clamp(1, 256);
    let mut instructions = Vec::with_capacity(limit.min(32));
    let mut constants: [Option<u64>; 31] = [None; 31];
    let mut pc = start_pc;
    let mut direct_link_target = None;

    for _ in 0..limit {
        let word = fetch(pc).map_err(|_| DecodeError { pc, word: 0, class: "instruction fetch outside guest RAM" })?;
        let mut decoded = decode_a64(pc, word)?;
        match decoded.op {
            Operation::MoveWide { sf, kind, rd, imm, shift } if rd < 31 => {
                let width_mask = if sf { u64::MAX } else { u32::MAX as u64 };
                let part = (imm as u64) << shift;
                let known = match kind {
                    0 => Some(!part & width_mask), // MOVN
                    2 => Some(part),
                    3 => constants[rd as usize].map(|old| (old & !(0xFFFFu64 << shift)) | part),
                    _ => None,
                };
                if let Some(value) = known {
                    let value = value & width_mask;
                    decoded.op = Operation::LoadImm { rd, value };
                    constants[rd as usize] = Some(value);
                } else {
                    constants[rd as usize] = None;
                }
            }
            Operation::AddSubImm { sf, sub, set_flags: false, rd, rn, imm } if rd < 31 && rn < 31 => {
                if let Some(source) = constants[rn as usize] {
                    let mask = if sf { u64::MAX } else { u32::MAX as u64 };
                    let value = if sub { source.wrapping_sub(imm) } else { source.wrapping_add(imm) } & mask;
                    decoded.op = Operation::LoadImm { rd, value };
                    constants[rd as usize] = Some(value);
                } else { constants[rd as usize] = None; }
            }
            Operation::LoadImm { rd, value } if rd < 31 => constants[rd as usize] = Some(value),
            Operation::AddSubImm { rd, .. } | Operation::AddSubReg { rd, .. } | Operation::LogicalReg { rd, .. } | Operation::LogicalImm { rd, .. } if rd < 31 => constants[rd as usize] = None,
            Operation::LoadStoreUnsigned { load: true, rt, .. } if rt < 31 => constants[rt as usize] = None,
            Operation::LoadStoreUnscaled { load, rt, rn, mode, .. } => {
                if load && rt < 31 { constants[rt as usize] = None; }
                if (mode == 1 || mode == 3) && rn < 31 { constants[rn as usize] = None; }
            }
            Operation::ExclusiveLoad { rt, .. } if rt < 31 => constants[rt as usize] = None,
            Operation::ExclusiveStore { rs, .. } if rs < 31 => constants[rs as usize] = None,
            Operation::AtomicRmw { rt, .. } if rt < 31 => constants[rt as usize] = None,
            Operation::AtomicCas { rs, .. } if rs < 31 => constants[rs as usize] = None,
            Operation::SystemReg { read: true, rt, .. } if rt < 31 => constants[rt as usize] = None,
            _ => {}
        }
        let is_end = ends_block(decoded.op);
        if let Operation::Branch { offset, .. } = decoded.op { direct_link_target = Some((pc as i64).wrapping_add(offset) as u64); }
        instructions.push(decoded);
        pc = pc.wrapping_add(4);
        if is_end { break; }
    }

    Ok(TranslationBlock { guest_start: start_pc, instructions, direct_link_target })
}

fn ends_block(op: Operation) -> bool {
    matches!(op,
        Operation::Branch { .. } | Operation::BranchCond { .. } | Operation::CompareBranch { .. } |
        Operation::TestBranch { .. } | Operation::BranchReg { .. } | Operation::Exception(_) |
        Operation::ExceptionReturn | Operation::TlbInvalidate { .. } |
        Operation::LoadStoreUnsigned { load: false, .. } | Operation::LoadStoreUnscaled { load: false, .. } |
        Operation::AdvSimd { kind: 3 | 4, .. } |
        Operation::ExclusiveStore { .. } | Operation::AtomicRmw { .. } | Operation::AtomicCas { .. } |
        Operation::Hint { kind: 1 | 2 } | Operation::Barrier { kind: 2, .. })
}

fn read_reg(cpu: &CpuState, reg: u8) -> u64 { if reg == 31 { 0 } else { cpu.x[reg as usize] } }
fn read_base(cpu: &CpuState, reg: u8) -> u64 { if reg == 31 { cpu.sp } else { cpu.x[reg as usize] } }
fn write_reg(cpu: &mut CpuState, reg: u8, value: u64, sf: bool) {
    if reg < 31 { cpu.x[reg as usize] = if sf { value } else { value as u32 as u64 }; }
}
fn write_sp_or_reg(cpu: &mut CpuState, reg: u8, value: u64, sf: bool) {
    let value = if sf { value } else { value as u32 as u64 };
    if reg == 31 { cpu.sp = value; } else { cpu.x[reg as usize] = value; }
}
fn width_mask(sf: bool) -> u64 { if sf { u64::MAX } else { u32::MAX as u64 } }

fn shift_value(value: u64, shift: u8, amount: u8, width: u32) -> u64 {
    let mask = if width == 64 { u64::MAX } else { u32::MAX as u64 };
    let amount = (amount as u32) % width;
    let value = value & mask;
    match shift {
        0 => (value << amount) & mask,
        1 => value >> amount,
        2 => {
            if width == 64 { ((value as i64) >> amount) as u64 } else { ((value as i32) >> amount) as u32 as u64 }
        }
        3 => {
            if amount == 0 { value } else { ((value >> amount) | (value << (width - amount))) & mask }
        }
        _ => value,
    }
}

fn set_nz(cpu: &mut CpuState, value: u64, sf: bool) {
    let value = value & width_mask(sf);
    cpu.nzcv = 0;
    if value == 0 { cpu.nzcv |= 1 << 30; }
    if (if sf { value >> 63 } else { value >> 31 }) & 1 != 0 { cpu.nzcv |= 1 << 31; }
}

fn add_with_flags(cpu: &mut CpuState, left: u64, right: u64, result: u64, sf: bool) {
    let bits = if sf { 64 } else { 32 };
    let mask = width_mask(sf);
    let sign = 1u64 << (bits - 1);
    let a = left & mask;
    let b = right & mask;
    let res = result & mask;
    cpu.nzcv = 0;
    if res & sign != 0 { cpu.nzcv |= 1 << 31; }
    if res == 0 { cpu.nzcv |= 1 << 30; }
    let wide = (a as u128) + (b as u128);
    if (wide >> bits) & 1 != 0 { cpu.nzcv |= 1 << 29; }
    if (!(a ^ b) & (a ^ res) & sign) != 0 { cpu.nzcv |= 1 << 28; }
}

fn sub_with_flags(cpu: &mut CpuState, left: u64, right: u64, result: u64, sf: bool) {
    let bits = if sf { 64 } else { 32 };
    let mask = width_mask(sf);
    let sign = 1u64 << (bits - 1);
    let a = left & mask;
    let b = right & mask;
    let res = result & mask;
    cpu.nzcv = 0;
    if res & sign != 0 { cpu.nzcv |= 1 << 31; }
    if res == 0 { cpu.nzcv |= 1 << 30; }
    if a >= b { cpu.nzcv |= 1 << 29; }
    if ((a ^ b) & (a ^ res) & sign) != 0 { cpu.nzcv |= 1 << 28; }
}

fn condition_passed(nzcv: u32, condition: u8) -> bool {
    let n = nzcv >> 31 != 0;
    let z = (nzcv >> 30) & 1 != 0;
    let c = (nzcv >> 29) & 1 != 0;
    let v = (nzcv >> 28) & 1 != 0;
    match condition {
        0 => z, 1 => !z, 2 => c, 3 => !c, 4 => n, 5 => !n, 6 => v, 7 => !v,
        8 => c && !z, 9 => !c || z, 10 => n == v, 11 => n != v,
        12 => !z && (n == v), 13 => z || (n != v), 14 => true, _ => false,
    }
}

fn bus_load(memory: &GuestMemory, uart: &Pl011, address: u64, size: usize, pc: u64) -> Result<u64, ExecuteError> {
    if let Some(value) = uart.read(address, size) { return Ok(value); }
    memory.load(address, size).map_err(|source| ExecuteError::Memory { pc, source })
}

fn bus_store(memory: &mut GuestMemory, uart: &mut Pl011, address: u64, size: usize, value: u64, pc: u64) -> Result<bool, ExecuteError> {
    if uart.write(address, size, value) { return Ok(false); }
    memory.store(address, size, value).map_err(|source| ExecuteError::Memory { pc, source })?;
    Ok(true)
}

/// Native lowering 的 Load/Store 语义入口。机器码本身完成地址计算，helper 只执行
/// guest bus 访问和 writeback；返回 0 表示成功，非零表示 guest 访存异常。
#[no_mangle]
pub unsafe extern "C" fn droidwin_native_mem_access(
    cpu: *mut CpuState,
    memory: *mut GuestMemory,
    uart: *mut Pl011,
    pc: u64,
    address: u64,
    packed: u64,
    writeback_value: u64,
) -> i32 {
    if cpu.is_null() || memory.is_null() || uart.is_null() { return -2; }
    let cpu = &mut *cpu;
    let memory = &mut *memory;
    let uart = &mut *uart;
    let access_size = 1usize << ((packed & 3) as u32);
    // 普通 A64 load/store 允许非对齐访问（具体约束由 guest SCTLR.A 决定；本阶段按 A=0）。
    let load = ((packed >> 2) & 1) != 0;
    let rt = ((packed >> 3) & 31) as u8;
    let rn = ((packed >> 8) & 31) as u8;
    let writeback = ((packed >> 13) & 1) != 0;

    if load {
        match bus_load(memory, uart, address, access_size, pc) {
            Ok(value) => write_reg(cpu, rt, value, access_size == 8),
            Err(_) => return 1,
        }
    } else if bus_store(memory, uart, address, access_size, read_reg(cpu, rt), pc).is_err() {
        return 1;
    }
    if writeback { write_sp_or_reg(cpu, rn, writeback_value, true); }
    0
}

/// 原生向量访存前进行 guest RAM 边界检查，并在写入时标记受保护的 SMC 代码页。
/// 返回的宿主地址只允许当前 TB 立即使用；不跨调用保存，不支持 guest RAM 扩容。
#[no_mangle]
pub unsafe extern "C" fn droidwin_native_guest_mem_ptr(
    memory: *mut GuestMemory,
    guest_address: u64,
    size: u64,
    write: u32,
) -> *mut u8 {
    if memory.is_null() { return std::ptr::null_mut(); }
    let memory = &mut *memory;
    let Ok(size) = usize::try_from(size) else { return std::ptr::null_mut(); };
    memory.host_pointer(guest_address, size, write != 0).unwrap_or(std::ptr::null_mut())
}

/// LDXR/LDAXR/STXR/STLXR 的单 vCPU exclusive monitor 语义。
/// 多 vCPU/跨线程原子性尚未实现，运行器只创建一个 guest CPU。
#[no_mangle]
pub unsafe extern "C" fn droidwin_native_exclusive_access(
    cpu: *mut CpuState,
    memory: *mut GuestMemory,
    uart: *mut Pl011,
    pc: u64,
    address: u64,
    packed: u64,
) -> i32 {
    if cpu.is_null() || memory.is_null() || uart.is_null() { return -2; }
    let cpu = &mut *cpu;
    let memory = &mut *memory;
    let uart = &mut *uart;
    let access_size = 1usize << ((packed & 3) as u32);
    if address & (access_size as u64 - 1) != 0 { return 1; }
    let load = ((packed >> 2) & 1) != 0;
    let rt = ((packed >> 3) & 31) as u8;
    let rs = ((packed >> 8) & 31) as u8;
    let ordered = ((packed >> 18) & 1) != 0;

    if load {
        match bus_load(memory, uart, address, access_size, pc) {
            Ok(value) => {
                write_reg(cpu, rt, value, access_size == 8);
                cpu.exclusive_address = address;
                cpu.exclusive_generation = memory.generation;
                cpu.exclusive_valid = true;
                if ordered { fence(Ordering::Acquire); }
            }
            Err(_) => return 1,
        }
    } else {
        if ordered { fence(Ordering::Release); }
        let succeeded = cpu.exclusive_valid
            && cpu.exclusive_address == address
            && cpu.exclusive_generation == memory.generation;
        cpu.exclusive_valid = false;
        if succeeded {
            if bus_store(memory, uart, address, access_size, read_reg(cpu, rt), pc).is_err() { return 1; }
            write_reg(cpu, rs, 0, false);
        } else {
            write_reg(cpu, rs, 1, false);
        }
        fence(Ordering::SeqCst);
    }
    0
}

/// 单 guest vCPU 的 LSE 原子语义 helper。
/// 单线程执行器中 read/modify/write 不会与另一个 guest vCPU 并发；跨 vCPU 原子性尚未实现。
#[no_mangle]
pub unsafe extern "C" fn droidwin_native_atomic_access(
    cpu: *mut CpuState,
    memory: *mut GuestMemory,
    uart: *mut Pl011,
    pc: u64,
    address: u64,
    packed: u64,
) -> i32 {
    if cpu.is_null() || memory.is_null() || uart.is_null() { return -2; }
    let cpu = &mut *cpu;
    let memory = &mut *memory;
    let uart = &mut *uart;
    let size_code = (packed & 3) as u8;
    let access_size = 1usize << size_code;
    if address & (access_size as u64 - 1) != 0 { return 1; }
    let kind = ((packed >> 2) & 0xF) as u8;
    let rs = ((packed >> 6) & 31) as u8;
    let rt = ((packed >> 11) & 31) as u8;
    let acquire = (packed >> 16) & 1 != 0;
    let release = (packed >> 17) & 1 != 0;
    let is_cas = (packed >> 18) & 1 != 0;
    if release { fence(Ordering::Release); }
    let old = match bus_load(memory, uart, address, access_size, pc) {
        Ok(value) => value, Err(_) => return 1,
    };
    let width_mask = match size_code { 0 => 0xFF, 1 => 0xFFFF, 2 => 0xFFFF_FFFF, _ => u64::MAX };
    let operand = read_reg(cpu, rs) & width_mask;
    if is_cas {
        // CAS 将观察到的旧值回写到 Rs；仅在旧值等于 compare 时写入 Rt。
        let replacement = read_reg(cpu, rt) & width_mask;
        if old == operand {
            if bus_store(memory, uart, address, access_size, replacement, pc).is_err() { return 1; }
        }
        write_reg(cpu, rs, old, size_code == 3);
    } else {
        let new_value = match kind {
            0 => old.wrapping_add(operand) & width_mask, // LDADD
            1 => old & !operand & width_mask,            // LDCLR
            2 => old ^ operand,                          // LDEOR
            3 => old | operand,                          // LDSET
            4 => {                                        // LDSMAX
                let (a, b) = signed_pair(old, operand, size_code); if a >= b { old } else { operand }
            }
            5 => {                                        // LDSMIN
                let (a, b) = signed_pair(old, operand, size_code); if a <= b { old } else { operand }
            }
            6 => old.max(operand),                        // LDUMAX
            7 => old.min(operand),                        // LDUMIN
            8 => operand,                                 // SWP
            _ => return 2,
        } & width_mask;
        if bus_store(memory, uart, address, access_size, new_value, pc).is_err() { return 1; }
        write_reg(cpu, rt, old, size_code == 3);
    }
    if acquire { fence(Ordering::Acquire); }
    fence(Ordering::SeqCst);
    0
}

fn signed_pair(left: u64, right: u64, size_code: u8) -> (i64, i64) {
    match size_code {
        0 => (left as u8 as i8 as i64, right as u8 as i8 as i64),
        1 => (left as u16 as i16 as i64, right as u16 as i16 as i64),
        2 => (left as u32 as i32 as i64, right as u32 as i32 as i64),
        _ => (left as i64, right as i64),
    }
}

/// Windows 启动早期常见 ID/EL1 系统寄存器的受限模型。
/// ID_* 值刻意报告保守能力；控制寄存器只保存/回读，不实现 MMU/异常副作用。
#[no_mangle]
pub unsafe extern "C" fn droidwin_native_sysreg_access(
    cpu: *mut CpuState,
    key: u32,
    rt: u32,
    read: u32,
) -> i32 {
    if cpu.is_null() { return -2; }
    let cpu = &mut *cpu;
    let key = key as u16;
    let rt = rt as u8;
    if read != 0 {
        let value = match key {
            0xC212 => 0x4,         // CurrentEL = EL1
            0xC000 => 0x410F_D034, // MIDR_EL1：Cortex-A 风格实现标识
            0xC005 => 0x8000_0000, // MPIDR_EL1：单 vCPU
            // ID_AA64PFR/DFR/AFR/ISAR/MMFR：保守地不宣称可选功能。
            0xC020 | 0xC021 | 0xC028 | 0xC029 | 0xC030 | 0xC031 |
            0xC038 | 0xC039 | 0xC040 | 0xC041 | 0xC042 => 0,
            // SCTLR/CPACR/TTBR/TCR/SPSR/ELR/MAIR/VBAR 状态寄存器仅存储回读。
            0xC080 | 0xC082 | 0xC100 | 0xC101 | 0xC102 |
            0xC200 | 0xC201 | 0xC510 | 0xC600 => *cpu.sysregs.get(&key).unwrap_or(&0),
            _ => return 2,
        };
        write_reg(cpu, rt, value, true);
    } else {
        match key {
            0xC080 | 0xC082 | 0xC100 | 0xC101 | 0xC102 |
            0xC200 | 0xC201 | 0xC510 | 0xC600 => {
                let value = read_reg(cpu, rt);
                cpu.sysregs.insert(key, value);
            }
            _ => return 2,
        }
    }
    0
}

/// 执行一个翻译基本块。未识别的系统寄存器/异常会以错误上报，不会吞掉。
fn lane_mask(bits: u32) -> u64 { if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 } }
fn get_lane(v: [u64; 2], index: usize, bits: u32) -> u64 {
    let bit = index * bits as usize;
    let half = bit / 64;
    let shift = bit % 64;
    if shift + bits as usize <= 64 { (v[half] >> shift) & lane_mask(bits) }
    else { ((v[half] >> shift) | (v[half + 1] << (64 - shift))) & lane_mask(bits) }
}
fn set_lane(v: &mut [u64; 2], index: usize, bits: u32, value: u64) {
    let bit = index * bits as usize;
    let half = bit / 64;
    let shift = bit % 64;
    let mask = lane_mask(bits) << shift;
    v[half] = (v[half] & !mask) | ((value << shift) & mask);
    if shift + bits as usize > 64 {
        let high_bits = shift + bits as usize - 64;
        let high_mask = lane_mask(high_bits as u32);
        v[half + 1] = (v[half + 1] & !high_mask) | ((value >> (64 - shift)) & high_mask);
    }
}

/// 测试主机/解释器验证使用的 AdvSIMD 语义实现；Android ARM64 正常执行时由 native lowering
/// 发射同一条宿主 SIMD 指令，不进入此路径。当前语义覆盖与 decoder whitelist 一致。
fn execute_advsimd(cpu: &mut CpuState, memory: &mut GuestMemory, word: u32, kind: u8, pc: u64) -> Result<(), ExecuteError> {
    let rd = (word & 31) as usize;
    let rn = ((word >> 5) & 31) as usize;
    let rm = ((word >> 16) & 31) as usize;
    if kind == 4 {
        let load = word & (1 << 22) != 0;
        let register_count = match (word >> 12) & 0xF { 0xA => 2usize, 0x2 => 4usize, _ => return Err(ExecuteError::InvalidInstructionState { pc }) };
        let base = if rn == 31 { cpu.sp } else { cpu.x[rn] };
        for index in 0..register_count {
            let address = base.wrapping_add((index * 16) as u64);
            let register = (rd + index) & 31;
            if load {
                let value = memory.load_u128(address).map_err(|source| ExecuteError::Memory { pc, source })?;
                cpu.v[register] = [value as u64, (value >> 64) as u64];
            } else {
                let value = cpu.v[register][0] as u128 | ((cpu.v[register][1] as u128) << 64);
                memory.store_u128(address, value).map_err(|source| ExecuteError::Memory { pc, source })?;
            }
        }
        return Ok(());
    }
    if kind == 3 {
        let load = word & 0xFFC0_0000 == 0x3DC0_0000;
        let base = if rn == 31 { cpu.sp } else { cpu.x[rn] };
        let address = base.wrapping_add((((word >> 10) & 0xFFF) as u64) * 16);
        if load {
            let value = memory.load_u128(address).map_err(|source| ExecuteError::Memory { pc, source })?;
            cpu.v[rd] = [value as u64, (value >> 64) as u64];
        } else {
            let value = cpu.v[rd][0] as u128 | ((cpu.v[rd][1] as u128) << 64);
            memory.store_u128(address, value).map_err(|source| ExecuteError::Memory { pc, source })?;
        }
        return Ok(());
    }
    if kind == 1 {
        let scalar_reg = rn;
        let scalar = if scalar_reg == 31 { 0 } else { cpu.x[scalar_reg] as u32 as u64 };
        let is_dup = word & 0xBF20_FC00 == 0x0E00_0C00;
        if is_dup {
            cpu.v[rd] = [scalar as u64 * 0x0000_0001_0000_0001u64, 0];
            cpu.v[rd][1] = cpu.v[rd][0];
        } else {
            let mut vector = cpu.v[rd];
            set_lane(&mut vector, 0, 32, scalar);
            cpu.v[rd] = vector;
        }
        return Ok(());
    }
    if kind == 2 {
        let lane = (word >> 16) & 31;
        let size = lane.trailing_zeros();
        let lane_bits = 8u32 << size.min(3);
        let index = (lane >> (size + 1)) as usize;
        let value = get_lane(cpu.v[rn], index, lane_bits);
        let destination = rd;
        if destination < 31 { cpu.x[destination] = value; }
        return Ok(());
    }

    let q = (word >> 30) & 1 != 0;
    let lane_count_bits = if q { 128u32 } else { 64u32 };
    let base = word & 0xBF20_FC00;
    let logical = word & 0xBFE0_FC00;
    let fp = word & 0xBF60_FC00;
    let shift = word & 0xBF80_FC00;
    let mut result = [0u64; 2];
    if matches!(logical, 0x0E20_1C00 | 0x0EA0_1C00 | 0x2E20_1C00 | 0x0E60_1C00) {
        let a = cpu.v[rn][0] as u128 | ((cpu.v[rn][1] as u128) << 64);
        let b = cpu.v[rm][0] as u128 | ((cpu.v[rm][1] as u128) << 64);
        let v = match logical { 0x0E20_1C00 => a & b, 0x0EA0_1C00 => a | b, 0x2E20_1C00 => a ^ b, _ => a & !b };
        result = [v as u64, (v >> 64) as u64];
    } else if matches!(fp, 0x0E20_D400 | 0x0EA0_D400 | 0x0E60_D400 | 0x0EE0_D400 | 0x2E20_DC00 | 0x2E60_DC00 | 0x2E20_FC00 | 0x2E60_FC00) {
        let bits = if word & (1 << 22) != 0 { 64 } else { 32 };
        let lanes = lane_count_bits / bits;
        for index in 0..lanes as usize {
            let a = get_lane(cpu.v[rn], index, bits);
            let b = get_lane(cpu.v[rm], index, bits);
            let value = if bits == 32 {
                let a = f32::from_bits(a as u32); let b = f32::from_bits(b as u32);
                let v = match fp { 0x0E20_D400 | 0x0E60_D400 => a + b, 0x0EA0_D400 | 0x0EE0_D400 => a - b, 0x2E20_DC00 | 0x2E60_DC00 => a * b, _ => a / b };
                v.to_bits() as u64
            } else {
                let a = f64::from_bits(a); let b = f64::from_bits(b);
                let v = match fp { 0x0E20_D400 | 0x0E60_D400 => a + b, 0x0EA0_D400 | 0x0EE0_D400 => a - b, 0x2E20_DC00 | 0x2E60_DC00 => a * b, _ => a / b };
                v.to_bits()
            };
            set_lane(&mut result, index, bits, value);
        }
    } else if matches!(base, 0x0E20_8400 | 0x2E20_8400 | 0x0E20_9C00 | 0x2E20_8C00 | 0x0E20_3400 | 0x0E20_3C00 | 0x0E20_0C00 | 0x2E20_0C00 | 0x0E20_2C00 | 0x2E20_2C00) {
        let bits = 8u32 << ((word >> 22) & 3);
        let lanes = lane_count_bits / bits;
        for index in 0..lanes as usize {
            let a = get_lane(cpu.v[rn], index, bits);
            let b = get_lane(cpu.v[rm], index, bits);
            let mask = lane_mask(bits);
            let signed_a = ((a << (64 - bits)) as i64) >> (64 - bits);
            let signed_b = ((b << (64 - bits)) as i64) >> (64 - bits);
            let value = match base {
                0x0E20_8400 => a.wrapping_add(b) & mask,
                0x2E20_8400 => a.wrapping_sub(b) & mask,
                0x0E20_9C00 => a.wrapping_mul(b) & mask,
                0x2E20_8C00 => if a == b { mask } else { 0 },
                0x0E20_3400 => if signed_a > signed_b { mask } else { 0 },
                0x0E20_3C00 => if signed_a >= signed_b { mask } else { 0 },
                0x0E20_0C00 | 0x2E20_0C00 => if base == 0x0E20_0C00 {
                    (signed_a.saturating_add(signed_b)).clamp(-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1) as u64 & mask
                } else { a.saturating_add(b).min(mask) },
                _ => if base == 0x0E20_2C00 {
                    signed_a.saturating_sub(signed_b).clamp(-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1) as u64 & mask
                } else { a.saturating_sub(b) & mask },
            };
            set_lane(&mut result, index, bits, value);
        }
    } else if matches!(shift, 0x0F00_5400 | 0x0F00_0400 | 0x2F00_0400) {
        let imm = (word >> 16) & 0x7F;
        let element_bits = 1u32 << (31 - imm.leading_zeros());
        let bits = element_bits.max(8).min(64);
        let amount = if shift == 0x0F00_5400 {
            imm.saturating_sub(bits)
        } else {
            bits.saturating_mul(2).saturating_sub(imm)
        };
        for index in 0..(lane_count_bits / bits) as usize {
            let value = get_lane(cpu.v[rn], index, bits);
            let shifted = if shift == 0x0F00_5400 { value.wrapping_shl(amount) & lane_mask(bits) }
                else if shift == 0x0F00_0400 { (((value << (64 - bits)) as i64) >> (64 - bits + amount)) as u64 & lane_mask(bits) }
                else { value >> amount };
            set_lane(&mut result, index, bits, shifted);
        }
    } else if base == 0x2E00_4000 { // EXT
        let a = cpu.v[rn][0].to_le_bytes().into_iter().chain(cpu.v[rn][1].to_le_bytes()).collect::<Vec<_>>();
        let b = cpu.v[rm][0].to_le_bytes().into_iter().chain(cpu.v[rm][1].to_le_bytes()).collect::<Vec<_>>();
        let mut combined = a; combined.extend_from_slice(&b);
        let start = ((word >> 11) & 0xF) as usize;
        let mut bytes = [0u8; 16]; bytes.copy_from_slice(&combined[start..start + 16]);
        let value = u128::from_le_bytes(bytes); result = [value as u64, (value >> 64) as u64];
    } else if matches!(base, 0x0E00_2800 | 0x0E00_3800 | 0x0E00_1800) {
        let bits = 8u32 << ((word >> 22) & 3); let lanes = lane_count_bits / bits;
        let mut out = 0usize;
        if base == 0x0E00_1800 { // UZP1：先取 Rn 的偶数 lane，再取 Rm 的偶数 lane
            for index in 0..(lanes / 2) as usize {
                set_lane(&mut result, index, bits, get_lane(cpu.v[rn], index * 2, bits));
                set_lane(&mut result, (lanes / 2) as usize + index, bits, get_lane(cpu.v[rm], index * 2, bits));
            }
        } else {
            for index in 0..(lanes / 2) as usize {
                let pair = if base == 0x0E00_2800 { // TRN1：交错偶数 lane
                    [get_lane(cpu.v[rn], index * 2, bits), get_lane(cpu.v[rm], index * 2, bits)]
                } else { // ZIP1：交错每个输入向量的低半部分
                    [get_lane(cpu.v[rn], index, bits), get_lane(cpu.v[rm], index, bits)]
                };
                set_lane(&mut result, index * 2, bits, pair[0]);
                set_lane(&mut result, index * 2 + 1, bits, pair[1]);
            }
        }
    } else if base == 0x0E00_0000 { // TBL (single 16-byte table register)
        let table = cpu.v[rn]; let indices = cpu.v[rm];
        for i in 0..16 { let index = get_lane(indices, i, 8) as usize; let value = if index < 16 { get_lane(table, index, 8) } else { 0 }; set_lane(&mut result, i, 8, value); }
    } else {
        return Err(ExecuteError::InvalidInstructionState { pc });
    }
    cpu.v[rd] = result;
    Ok(())
}

pub fn execute_tb(tb: &TranslationBlock, cpu: &mut CpuState, memory: &mut GuestMemory, uart: &mut Pl011) -> Result<(), ExecuteError> {
    for instruction in &tb.instructions {
        let pc = instruction.pc;
        // AdvSIMD ST/结构化存储也可能改写已翻译代码页；记录本条指令前的待处理页数，
        // 在指令完成后检测新增失效并立即退出 TB，避免继续执行旧翻译。
        let pending_smc_before = memory.invalidated_code_pages.len();
        if cpu.pc != pc && cpu.pc != tb.guest_start && cpu.instruction_count == 0 {
            return Err(ExecuteError::InvalidInstructionState { pc: cpu.pc });
        }
        cpu.pc = pc.wrapping_add(4);
        cpu.instruction_count = cpu.instruction_count.wrapping_add(1);
        match instruction.op {
            Operation::AddSubImm { sf, sub, set_flags, rd, rn, imm } => {
                let left = read_base(cpu, rn) & width_mask(sf);
                let result = if sub { left.wrapping_sub(imm) } else { left.wrapping_add(imm) } & width_mask(sf);
                if set_flags { if sub { sub_with_flags(cpu, left, imm, result, sf); } else { add_with_flags(cpu, left, imm, result, sf); } }
                if set_flags { write_reg(cpu, rd, result, sf); } else { write_sp_or_reg(cpu, rd, result, sf); }
            }
            Operation::AddSubReg { sf, sub, set_flags, rd, rn, rm, shift, amount } => {
                let left = read_reg(cpu, rn) & width_mask(sf);
                let right = shift_value(read_reg(cpu, rm), shift, amount, if sf { 64 } else { 32 }) & width_mask(sf);
                let result = if sub { left.wrapping_sub(right) } else { left.wrapping_add(right) } & width_mask(sf);
                if set_flags { if sub { sub_with_flags(cpu, left, right, result, sf); } else { add_with_flags(cpu, left, right, result, sf); } }
                write_reg(cpu, rd, result, sf);
            }
            Operation::LogicalReg { sf, opc, invert_rm, rd, rn, rm, shift, amount } => {
                let width = if sf { 64 } else { 32 };
                let mask = width_mask(sf);
                let left = read_reg(cpu, rn) & mask;
                let mut right = shift_value(read_reg(cpu, rm), shift, amount, width) & mask;
                if invert_rm { right = !right & mask; }
                let result = match opc { 0 => left & right, 1 => left | right, 2 => left ^ right, 3 => left & right, _ => 0 } & mask;
                if opc == 3 { set_nz(cpu, result, sf); }
                write_reg(cpu, rd, result, sf);
            }
            Operation::LogicalImm { sf, opc, rd, rn, mask } => {
                let left = read_reg(cpu, rn) & width_mask(sf);
                let mask = mask & width_mask(sf);
                let result = match opc { 0 => left & mask, 1 => left | mask, 2 => left ^ mask, 3 => left & mask, _ => 0 };
                if opc == 3 { set_nz(cpu, result, sf); }
                write_reg(cpu, rd, result, sf);
            }
            Operation::MoveWide { sf, kind, rd, imm, shift } => {
                let mask = width_mask(sf);
                let part = (imm as u64) << shift;
                let old = read_reg(cpu, rd);
                let value = match kind { 0 => !part, 2 => part, 3 => (old & !(0xFFFFu64 << shift)) | part, _ => part } & mask;
                write_reg(cpu, rd, value, sf);
            }
            Operation::LoadImm { rd, value } => write_reg(cpu, rd, value, true),
            Operation::Adr { page, rd, offset } => {
                let base = if page { pc & !0xFFF } else { pc };
                let byte_offset = if page { (offset << 12) as u64 } else { offset as u64 };
                let value = base.wrapping_add(byte_offset);
                write_reg(cpu, rd, value, true);
            }
            Operation::Branch { offset, link } => {
                if link { cpu.x[30] = pc.wrapping_add(4); }
                cpu.pc = (pc as i64).wrapping_add(offset) as u64;
                break;
            }
            Operation::BranchCond { offset, cond } => {
                if condition_passed(cpu.nzcv, cond) { cpu.pc = (pc as i64).wrapping_add(offset) as u64; break; }
            }
            Operation::CompareBranch { sf, nonzero, rt, offset } => {
                let value = read_reg(cpu, rt) & width_mask(sf);
                if (value != 0) == nonzero { cpu.pc = (pc as i64).wrapping_add(offset) as u64; break; }
            }
            Operation::TestBranch { nonzero, rt, bit, offset } => {
                let set = (read_reg(cpu, rt) >> bit) & 1 != 0;
                if set == nonzero { cpu.pc = (pc as i64).wrapping_add(offset) as u64; break; }
            }
            Operation::LoadStoreUnsigned { size, load, rt, rn, offset } => {
                let bytes = 1usize << size;
                let address = read_base(cpu, rn).wrapping_add(offset);
                if load {
                    let value = bus_load(memory, uart, address, bytes, pc)?;
                    write_reg(cpu, rt, value, size == 3);
                } else {
                    if bus_store(memory, uart, address, bytes, read_reg(cpu, rt), pc)? { break; }
                }
            }
            Operation::LoadStoreUnscaled { size, load, rt, rn, offset, mode } => {
                let bytes = 1usize << size;
                let base = read_base(cpu, rn);
                let address = match mode { 1 => base, 3 => base.wrapping_add(offset as u64), _ => base.wrapping_add(offset as u64) };
                if load {
                    let value = bus_load(memory, uart, address, bytes, pc)?;
                    write_reg(cpu, rt, value, size == 3);
                } else {
                    let wrote_guest_ram = bus_store(memory, uart, address, bytes, read_reg(cpu, rt), pc)?;
                    if mode == 1 || mode == 3 { write_sp_or_reg(cpu, rn, base.wrapping_add(offset as u64), true); }
                    if wrote_guest_ram { break; }
                }
                if load && (mode == 1 || mode == 3) { write_sp_or_reg(cpu, rn, base.wrapping_add(offset as u64), true); }
            }
            Operation::BranchReg { kind, rn } => {
                if kind == 2 { cpu.x[30] = pc.wrapping_add(4); }
                cpu.pc = read_reg(cpu, rn);
                break;
            }
            Operation::FpArithmetic { precision, kind, rd, rn, rm } => {
                if precision == 32 {
                    let left = f32::from_bits(cpu.v[rn as usize][0] as u32);
                    let right = f32::from_bits(cpu.v[rm as usize][0] as u32);
                    let result = match kind {
                        0 => left + right, 1 => left - right, 2 => left * right, 3 => left / right,
                        _ => return Err(ExecuteError::InvalidInstructionState { pc }),
                    };
                    cpu.v[rd as usize] = [result.to_bits() as u64, 0];
                } else {
                    let left = f64::from_bits(cpu.v[rn as usize][0]);
                    let right = f64::from_bits(cpu.v[rm as usize][0]);
                    let result = match kind {
                        0 => left + right, 1 => left - right, 2 => left * right, 3 => left / right,
                        _ => return Err(ExecuteError::InvalidInstructionState { pc }),
                    };
                    cpu.v[rd as usize] = [result.to_bits(), 0];
                }
            }
            Operation::AdvSimd { word, kind } => {
                execute_advsimd(cpu, memory, word, kind, pc)?;
            }
            Operation::ExclusiveLoad { acquire, size, rt, rn } => {
                let address = read_base(cpu, rn);
                let access_size = 1usize << size;
                let value = bus_load(memory, uart, address, access_size, pc)?;
                write_reg(cpu, rt, value, size == 3);
                cpu.exclusive_address = address;
                cpu.exclusive_generation = memory.generation;
                cpu.exclusive_valid = true;
                if acquire { fence(Ordering::Acquire); }
            }
            Operation::ExclusiveStore { release, size, rs, rt, rn } => {
                let address = read_base(cpu, rn);
                let access_size = 1usize << size;
                if release { fence(Ordering::Release); }
                let succeeded = cpu.exclusive_valid
                    && cpu.exclusive_address == address
                    && cpu.exclusive_generation == memory.generation;
                cpu.exclusive_valid = false;
                if succeeded {
                    let _ = bus_store(memory, uart, address, access_size, read_reg(cpu, rt), pc)?;
                    write_reg(cpu, rs, 0, false);
                } else {
                    write_reg(cpu, rs, 1, false);
                }
                fence(Ordering::SeqCst);
            }
            Operation::AtomicRmw { acquire, release, size, kind, rs, rt, rn } => {
                let address = read_base(cpu, rn);
                let packed = (size as u64) | ((kind as u64) << 2) | ((rs as u64) << 6) |
                    ((rt as u64) << 11) | ((acquire as u64) << 16) | ((release as u64) << 17);
                let status = unsafe { droidwin_native_atomic_access(cpu, memory, uart, pc, address, packed) };
                if status != 0 { return Err(ExecuteError::Memory { pc, source: MemoryError::OutOfBounds { address, size: 1usize << size } }); }
                break;
            }
            Operation::AtomicCas { acquire, release, size, rs, rt, rn } => {
                let address = read_base(cpu, rn);
                let packed = (size as u64) | ((rs as u64) << 6) | ((rt as u64) << 11) |
                    ((acquire as u64) << 16) | ((release as u64) << 17) | (1 << 18);
                let status = unsafe { droidwin_native_atomic_access(cpu, memory, uart, pc, address, packed) };
                if status != 0 { return Err(ExecuteError::Memory { pc, source: MemoryError::OutOfBounds { address, size: 1usize << size } }); }
                break;
            }
            Operation::SystemReg { read, rt, key } => {
                // native 与解释 fallback 共用一个白名单，避免 MRS/MSR 行为分叉。
                let status = unsafe {
                    droidwin_native_sysreg_access(cpu as *mut CpuState, key as u32, rt as u32, read as u32)
                };
                if status != 0 {
                    return Err(ExecuteError::UnsupportedSystemRegister { pc, key });
                }
            }
            Operation::Exception(exception) => {
                cpu.last_exception = Some(exception);
                return Err(ExecuteError::GuestException { pc, exception });
            }
            Operation::ExceptionReturn => {
                let elr = *cpu.sysregs.get(&0xC201).unwrap_or(&0);
                cpu.pc = elr;
                break;
            }
            Operation::TlbInvalidate { .. } => {
                // The legacy standalone runner has no guest MMU/TLB. Preserve
                // instruction ordering; the machine CPU path performs invalidation.
                fence(Ordering::SeqCst);
            }
            Operation::Barrier { kind, .. } => {
                match kind { 0 => fence(Ordering::SeqCst), 1 => fence(Ordering::SeqCst), _ => fence(Ordering::SeqCst) }
            }
            Operation::Hint { kind } => match kind {
                1 | 2 => { cpu.halted = true; break; } // WFE/WFI：本阶段作为可唤醒的块结束事件
                0 | 3 | 4 => {} // NOP/SEV/SEVL
                _ => return Err(ExecuteError::InvalidInstructionState { pc }),
            },
        }
        if memory.invalidated_code_pages.len() > pending_smc_before {
            // cpu.pc 在指令执行前已设为 pc+4；runner 将先处理页失效/去链化，再继续 guest。
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_hello_program_instructions() {
        assert!(matches!(decode_a64(0x400000, 0xD2A12000).unwrap().op, Operation::MoveWide { .. }));
        assert!(matches!(decode_a64(0x400004, 0x100000C1).unwrap().op, Operation::Adr { .. }));
        assert!(matches!(decode_a64(0x400008, 0x38401422).unwrap().op, Operation::LoadStoreUnscaled { load: true, mode: 1, .. }));
        assert!(matches!(decode_a64(0x40000C, 0x34000062).unwrap().op, Operation::CompareBranch { .. }));
        assert!(matches!(decode_a64(0x400010, 0x39000002).unwrap().op, Operation::LoadStoreUnsigned { load: false, .. }));
        assert!(matches!(decode_a64(0x400014, 0x17FFFFFD).unwrap().op, Operation::Branch { .. }));
    }

    #[test]
    fn decodes_logical_immediate_masks() {
        let cases = [
            (0x9240_1C20u32, 0xFFu64),
            (0xB278_1FE2u32, 0xFF00u64),
            (0x7208_9C83u32, 0xFF00_FF00u64),
            (0x9241_04C5u32, 0x8000_0000_0000_0001u64),
        ];
        for (word, expected_mask) in cases {
            let decoded = decode_a64(0x1000, word).unwrap();
            match decoded.op {
                Operation::LogicalImm { mask, .. } => assert_eq!(mask, expected_mask),
                other => panic!("expected logical immediate, got {other:?}"),
            }
        }
    }

    #[test]
    fn cpu_state_vector_bank_is_16_byte_aligned_for_native_q_load_store() {
        use std::mem::{align_of, offset_of};
        assert_eq!(align_of::<CpuState>(), 16);
        assert_eq!(offset_of!(CpuState, v) % 16, 0);
    }

    #[test]
    fn logical_immediate_semantics_are_executed() {
        let decoded = decode_a64(0x1000, 0x9240_1C20).unwrap(); // AND x0, x1, #0xff
        let block = TranslationBlock { guest_start: 0x1000, instructions: vec![decoded], direct_link_target: None };
        let mut cpu = CpuState::default();
        cpu.pc = 0x1000;
        cpu.x[1] = 0x1234_5678_9ABC_DEF0;
        let mut memory = GuestMemory::new(0, 0x1000);
        let mut uart = Pl011::default();
        execute_tb(&block, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[0], 0xF0);
    }

    #[test]
    fn decodes_native_advsimd_integer_fp_compare_shift_and_shuffle_subset() {
        let words = [
            0x4E22_8420u32, // ADD V0.16B,V1.16B,V2.16B
            0x4E22_D420,     // FADD V0.4S,V1.4S,V2.4S
            0x6EA2_8C20,     // CMEQ V0.4S,V1.4S,V2.4S
            0x4F23_5420,     // SHL V0.4S,V1.4S,#3
            0x4E62_0C20,     // SQADD V0.8H,V1.8H,V2.8H
            0x6E02_4020,     // EXT V0.16B,V1.16B,V2.16B,#8
            0x4E82_2820,     // TRN1 V0.4S,V1.4S,V2.4S
            0x4E02_0020,     // TBL V0.16B,{V1.16B},V2.16B
            0x3DC0_0420,     // LDR Q0,[X1,#16]
            0x3D80_0420,     // STR Q0,[X1,#16]
            0x0E04_3C20,     // UMOV W0,V1.S[0]
        ];
        for word in words {
            assert!(matches!(decode_a64(0x8000, word).unwrap().op, Operation::AdvSimd { .. }), "{word:#010x}");
        }
    }

    #[test]
    fn executes_native_advsimd_semantic_reference_for_add_fp_and_umov() {
        let add = decode_a64(0x1000, 0x4EA2_8420).unwrap(); // ADD V0.4S,V1.4S,V2.4S
        let mut cpu = CpuState::default();
        cpu.pc = 0x1000;
        cpu.v[1] = [1 | (2u64 << 32), 3 | (4u64 << 32)];
        cpu.v[2] = [10 | (20u64 << 32), 30 | (40u64 << 32)];
        let mut memory = GuestMemory::new(0, 0x1000);
        let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x1000, instructions: vec![add], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.v[0], [11 | (22u64 << 32), 33 | (44u64 << 32)]);

        cpu.pc = 0x1004;
        cpu.v[1] = [1.5f32.to_bits() as u64 | ((2.5f32.to_bits() as u64) << 32), 0];
        cpu.v[2] = [0.5f32.to_bits() as u64 | ((1.5f32.to_bits() as u64) << 32), 0];
        let fadd = decode_a64(0x1004, 0x4E22_D420).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1004, instructions: vec![fadd], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(f32::from_bits(cpu.v[0][0] as u32), 2.0);
        assert_eq!(f32::from_bits((cpu.v[0][0] >> 32) as u32), 4.0);

        let umov = decode_a64(0x1008, 0x0E04_3C20).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1008, instructions: vec![umov], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[0] as u32, 1.5f32.to_bits());
    }


    #[test]
    fn decodes_and_executes_ld1_st1_multiple_q_registers() {
        let ld1 = decode_a64(0x1000, 0x4C40_A020).unwrap(); // LD1 {V0.16B,V1.16B},[X1]
        let st1 = decode_a64(0x1004, 0x4C00_A040).unwrap(); // ST1 {V0.16B,V1.16B},[X2]
        assert!(matches!(ld1.op, Operation::AdvSimd { kind: 4, .. }));
        assert!(matches!(st1.op, Operation::AdvSimd { kind: 4, .. }));
        let mut cpu = CpuState::default(); cpu.pc = 0x1000; cpu.x[1] = 0x1100; cpu.x[2] = 0x1200;
        let mut memory = GuestMemory::new(0x1000, 0x1000);
        memory.store_u128(0x1100, 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00).unwrap();
        memory.store_u128(0x1110, 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210).unwrap();
        let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x1000, instructions: vec![ld1], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1004, instructions: vec![st1], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(memory.load_u128(0x1200).unwrap(), 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00);
        assert_eq!(memory.load_u128(0x1210).unwrap(), 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
    }

    #[test]
    fn ld1_st1_four_q_register_form_round_trips_all_registers() {
        let ld1 = decode_a64(0x1100, 0x4C40_20C2).unwrap(); // LD1 {V2.16B..V5.16B},[X6]
        let st1 = decode_a64(0x1104, 0x4C00_20E2).unwrap(); // ST1 {V2.16B..V5.16B},[X7]
        assert!(matches!(ld1.op, Operation::AdvSimd { kind: 4, .. }));
        assert!(matches!(st1.op, Operation::AdvSimd { kind: 4, .. }));
        let mut cpu = CpuState::default();
        cpu.pc = 0x1100;
        cpu.x[6] = 0x1300;
        cpu.x[7] = 0x1400;
        let mut memory = GuestMemory::new(0x1000, 0x1000);
        let expected = [
            0x0001_0203_0405_0607_0809_0A0B_0C0D_0E0Fu128,
            0x1011_1213_1415_1617_1819_1A1B_1C1D_1E1Fu128,
            0x2021_2223_2425_2627_2829_2A2B_2C2D_2E2Fu128,
            0x3031_3233_3435_3637_3839_3A3B_3C3D_3E3Fu128,
        ];
        for (index, value) in expected.iter().enumerate() {
            memory.store_u128(0x1300 + (index as u64) * 16, *value).unwrap();
        }
        let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x1100, instructions: vec![ld1], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1104, instructions: vec![st1], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        for (index, value) in expected.iter().enumerate() {
            assert_eq!(memory.load_u128(0x1400 + (index as u64) * 16).unwrap(), *value);
        }
    }

    #[test]
    fn advsimd_arithmetic_compare_saturate_shift_and_shuffle_semantics() {
        let mut cpu = CpuState::default();
        let mut memory = GuestMemory::new(0, 0x1000);
        let mut uart = Pl011::default();

        // 4×32 位整数运算：ADD/SUB/MUL 与比较掩码。
        cpu.v[1] = [1 | (2u64 << 32), 3 | (4u64 << 32)];
        cpu.v[2] = [10 | (20u64 << 32), 30 | (40u64 << 32)];
        let run = |cpu: &mut CpuState, word: u32, memory: &mut GuestMemory, uart: &mut Pl011| {
            let insn = decode_a64(0x1800, word).unwrap();
            execute_tb(&TranslationBlock { guest_start: 0x1800, instructions: vec![insn], direct_link_target: None }, cpu, memory, uart).unwrap();
        };
        run(&mut cpu, 0x6EA2_8420, &mut memory, &mut uart); // SUB V0.4S,V1.4S,V2.4S
        assert_eq!(cpu.v[0], [0xFFFF_FFEE_FFFF_FFF7, 0xFFFF_FFDC_FFFF_FFE5]);
        run(&mut cpu, 0x4EA2_9C20, &mut memory, &mut uart); // MUL V0.4S,V1.4S,V2.4S
        assert_eq!(cpu.v[0], [10 | (40u64 << 32), 90 | (160u64 << 32)]);
        run(&mut cpu, 0x6EA2_8C20, &mut memory, &mut uart); // CMEQ
        assert_eq!(cpu.v[0], [0, 0]);
        run(&mut cpu, 0x4EA2_3420, &mut memory, &mut uart); // CMGT (1>10 etc false)
        assert_eq!(cpu.v[0], [0, 0]);

        // SQADD 8-bit lane 饱和：120 + 20 => 127。
        cpu.v[1] = [0x1414_1414_1414_1414, 0x1414_1414_1414_1478];
        cpu.v[2] = [0x1414_1414_1414_1414, 0x1414_1414_1414_1414];
        run(&mut cpu, 0x4E22_0C20, &mut memory, &mut uart); // SQADD V0.16B,V1.16B,V2.16B
        assert_eq!(cpu.v[0][1] as u8, 0x7F);

        // SHL .4S #3：lane 0 的 3 变成 24。
        cpu.v[1] = [3, 0];
        run(&mut cpu, 0x4F23_5420, &mut memory, &mut uart);
        assert_eq!(cpu.v[0][0] as u32, 24);

        // EXT：从 V1||V2 的 byte offset 8 开始取 16 字节。
        cpu.v[1] = [0x0706_0504_0302_0100, 0x0F0E_0D0C_0B0A_0908];
        cpu.v[2] = [0x1716_1514_1312_1110, 0x1F1E_1D1C_1B1A_1918];
        run(&mut cpu, 0x6E02_4020, &mut memory, &mut uart); // EXT V0.16B,V1.16B,V2.16B,#8
        assert_eq!(cpu.v[0], [0x0F0E_0D0C_0B0A_0908, 0x1716_1514_1312_1110]);

        // ZIP1/TRN1/UZP1 的 lane 交织路径有各自编码与语义检查。
        cpu.v[1] = [1 | (2u64 << 32), 3 | (4u64 << 32)];
        cpu.v[2] = [10 | (20u64 << 32), 30 | (40u64 << 32)];
        run(&mut cpu, 0x4E82_3820, &mut memory, &mut uart); // ZIP1 V0.4S,V1.4S,V2.4S
        assert_eq!(cpu.v[0], [1 | (10u64 << 32), 2 | (20u64 << 32)]);
        run(&mut cpu, 0x4E82_2820, &mut memory, &mut uart); // TRN1
        assert_eq!(cpu.v[0], [1 | (10u64 << 32), 3 | (30u64 << 32)]);
        run(&mut cpu, 0x4E82_1820, &mut memory, &mut uart); // UZP1
        assert_eq!(cpu.v[0], [1 | (3u64 << 32), 10 | (30u64 << 32)]);
    }

    #[test]
    fn vector_native_memory_pointer_checks_bounds_and_marks_smc_page() {
        let mut memory = GuestMemory::new(0x4000, 0x2000);
        memory.protect_code_page(0x4000);
        let pointer = memory.host_pointer(0x4100, 16, true).unwrap();
        assert!(!pointer.is_null());
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x4000]);
        assert!(memory.host_pointer(0x5FF8, 16, false).is_err());
    }

    #[test]
    fn q_register_load_store_round_trip_uses_guest_memory() {
        let mut cpu = CpuState::default(); cpu.pc = 0x1000; cpu.x[1] = 0x1100; cpu.x[2] = 0x1200;
        let mut memory = GuestMemory::new(0x1000, 0x1000);
        memory.store_u128(0x1100, 0xDEAD_BEEF_1234_5678_90AB_CDEF_FEDC_BA98).unwrap();
        let load = decode_a64(0x1000, 0x3DC0_0020).unwrap(); // LDR Q0,[X1]
        let store = decode_a64(0x1004, 0x3D80_0040).unwrap(); // STR Q0,[X2]
        let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x1000, instructions: vec![load], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1004, instructions: vec![store], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(memory.load_u128(0x1200).unwrap(), 0xDEAD_BEEF_1234_5678_90AB_CDEF_FEDC_BA98);
    }

    #[test]
    fn tbl_selects_bytes_from_single_128_bit_table() {
        let mut cpu = CpuState::default();
        cpu.v[1] = [0x0706_0504_0302_0100, 0x0F0E_0D0C_0B0A_0908];
        cpu.v[2] = [0x000F_0002_0001_0000, 0x0011_000A_0008_0007];
        let insn = decode_a64(0x1000, 0x4E02_0020).unwrap(); // TBL V0.16B,{V1.16B},V2.16B
        let mut memory = GuestMemory::new(0, 0x1000); let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x1000, instructions: vec![insn], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.v[0][0], 0x000F_0002_0001_0000);
        assert_eq!(cpu.v[0][1], 0x0000_000A_0008_0007);
    }

    #[test]
    fn software_smc_tracking_invalidates_only_protected_code_pages() {
        let mut memory = GuestMemory::new(0x4000, 0x5000);
        memory.protect_code_page(0x4000);
        memory.protect_code_page(0x6000);
        memory.store(0x4800, 4, 0xD503_201F).unwrap();
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x4000]);
        memory.store(0x7000, 4, 0xD503_201F).unwrap();
        assert!(memory.take_invalidated_code_pages().is_empty());
        memory.store(0x5FFC, 8, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x6000]);
    }


    #[test]
    fn vector_host_pointer_marks_every_crossed_code_page_and_checks_bounds() {
        let mut memory = GuestMemory::new(0x4000, 0x4000);
        memory.protect_code_page(0x4000);
        memory.protect_code_page(0x5000);
        let pointer = memory.host_pointer(0x4FF8, 16, true).unwrap();
        assert!(!pointer.is_null());
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x4000, 0x5000]);
        assert!(memory.host_pointer(0x7FF8, 16, true).is_err());
        assert!(memory.take_invalidated_code_pages().is_empty());
    }

    #[test]
    fn software_smc_explicit_single_range_and_global_invalidation() {
        let mut memory = GuestMemory::new(0x4000, 0x8000);
        for page in [0x4000, 0x5000, 0x6000, 0x7000] { memory.protect_code_page(page); }
        memory.invalidate_code_page(0x5123);
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x5000]);
        memory.invalidate_code_range(0x4FF0, 0x2030);
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x4000, 0x5000, 0x6000, 0x7000]);
        memory.invalidate_all_code_pages();
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x4000, 0x5000, 0x6000, 0x7000]);
    }

    #[test]
    fn ins_writes_one_32_bit_lane_and_preserves_other_guest_lanes() {
        let mut cpu = CpuState::default();
        cpu.v[15] = [0x0000_0004_0000_0003, 0x0000_0006_0000_0005];
        cpu.x[4] = 73;
        let insn = decode_a64(0x1000, 0x4E04_1C8F).unwrap(); // INS V15.S[0],W4
        let mut memory = GuestMemory::new(0, 0x1000);
        let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x1000, instructions: vec![insn], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.v[15], [0x0000_0004_0000_0049, 0x0000_0006_0000_0005]);
    }

    #[test]
    fn umov_word_lane_one_uses_correct_32_bit_lane_index() {
        let mut cpu = CpuState::default();
        cpu.v[1] = [0xAABB_CCDD_1122_3344, 0x5566_7788_99AA_BBCC];
        let insn = decode_a64(0x1000, 0x0E0C_3C20).unwrap(); // UMOV W0,V1.S[1]
        let mut memory = GuestMemory::new(0, 0x1000);
        let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x1000, instructions: vec![insn], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[0] as u32, 0xAABB_CCDD);
    }

    #[test]
    fn interpreter_exits_translation_block_after_adv_simd_store_invalidates_code_page() {
        let mut memory = GuestMemory::new(0x4000, 0x2000);
        memory.store_u128(0x4100, 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00).unwrap();
        memory.protect_code_page(0x4000);
        let st1 = decode_a64(0x4000, 0x4C00_A000).unwrap(); // ST1 {V0,V1},[X0]
        let following = decode_a64(0x4004, 0xD282_4682).unwrap(); // MOVZ X2,#0x1234
        let mut cpu = CpuState::default();
        cpu.pc = 0x4000;
        cpu.x[0] = 0x4100;
        cpu.v[0] = [0x0102_0304_0506_0708, 0x1112_1314_1516_1718];
        cpu.v[1] = [0x2122_2324_2526_2728, 0x3132_3334_3536_3738];
        let mut uart = Pl011::default();
        execute_tb(&TranslationBlock { guest_start: 0x4000, instructions: vec![st1, following], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[2], 0, "following instruction must not execute after a code-page write");
        assert_eq!(cpu.pc, 0x4004);
        assert_eq!(memory.take_invalidated_code_pages(), vec![0x4000]);
    }

    #[test]
    fn unsupported_neon_is_reported_not_skipped() {
        let error = decode_a64(0x1000, 0x4E20_5820).unwrap_err(); // CNT V0.16B,V1.16B（当前明确未覆盖）
        assert_eq!(error.class, "AdvSIMD/FP encoding outside native lowering whitelist");
    }

    #[test]
    fn decodes_extended_neon_permute_reductions_widening_and_ldn_stn() {
        let words = [
            0x4E01_0C20, // DUP V0.16B,W1
            0x4E14_1CA4, // INS V4.S[2],W5
            0x6E08_40E6, // EXT
            0x4E20_1949, // REV16
            0x6E20_098B, // REV32
            0x4E20_09CD, // REV64
            0x4E91_2A0F, 0x4E94_6A72, // TRN1/TRN2
            0x4E97_3AD5, 0x4E9A_7B38, // ZIP1/ZIP2
            0x4E9D_1B9B, 0x4E80_5BFE, // UZP1/UZP2
            0x4E31_B841, 0x4E30_A883, 0x6E30_A8C5, 0x6E30_A885, 0x6E31_A885,
            0x0E2D_C18B, 0x2E30_C1EE, // SMULL/UMULL
            0x4C40_7024, 0x4C00_7049, // LD1/ST1 one register
            0x4C40_A021,             // LD1 two registers
            0x4C40_603C,             // LD1 three registers
            0x4C40_203C,             // LD1 four registers
            0x4C40_802A, 0x4C00_804A, // LD2/ST2
            0x4C40_402E, 0x4C00_404E, // LD3/ST3
            0x4C40_0034, 0x4C00_0054, // LD4/ST4
            0x4C00_A054, 0x4C00_6054, 0x4C00_2054, // ST1 2/3/4 registers
        ];
        for word in words {
            let decoded = decode_a64(0x9000, word).unwrap_or_else(|error| panic!("{word:#010x}: {error}"));
            assert!(matches!(decoded.op, Operation::AdvSimd { .. }), "{word:#010x}");
        }
        // 以下是 neon_extended_smoke.S 的汇编器实际编码，避免只测试手写猜测的 opcode。
        for word in [
            0x4E01_0CA0u32, 0x4E07_1CA0, 0x4E14_0423, 0x6E09_4420, 0x6E02_4023,
            0x4E20_1823, 0x6E20_0823, 0x4E20_0823,
            0x4E82_2823, 0x4E82_6823, 0x4E82_3823, 0x4E82_7823, 0x4E82_1823, 0x4E82_5823,
            0x4E31_B885, 0x4E30_A885, 0x4E31_A885, 0x6E30_A885, 0x6E31_A885,
            0x0E27_C0C8, 0x2E27_C0C8,
            0x4C40_7024, 0x4C40_A021, 0x4C40_603C, 0x4C40_203C,
            0x4C40_802A, 0x4C40_402E, 0x4C40_0034,
            0x4C00_7049, 0x4C00_A054, 0x4C00_6054, 0x4C00_2054,
            0x4C00_804A, 0x4C00_404E, 0x4C00_0054,
        ] {
            assert!(matches!(decode_a64(0x9200, word).unwrap_or_else(|error| panic!("ELF opcode {word:#010x}: {error}")).op,
                Operation::AdvSimd { .. }), "ELF AdvSIMD opcode {word:#010x} must decode");
        }
        // ADDV、signed/unsigned MAXV/MINV 必须全部解码为直接宿主 SIMD。
        for word in [0x4E31_B841, 0x4E30_A883, 0x6E30_A8C5, 0x6E30_A885, 0x6E31_A885] {
            assert!(matches!(decode_a64(0x9100, word).unwrap().op, Operation::AdvSimd { kind: 0, .. }), "reduction {word:#010x}");
        }
        for word in [0x4E41_1402, 0x4EC0_1422, 0x6E41_1C02, 0x6E40_3C22] {
            assert!(is_advsimd_fp16(word));
            assert!(matches!(decode_a64(0x9000, word).unwrap().op, Operation::AdvSimd { kind: 0, .. }));
        }
    }

    #[test]
    fn decodes_scalar_fp_and_exclusive_instructions() {
        assert!(matches!(decode_a64(0x1000, 0x1E22_2820).unwrap().op,
            Operation::FpArithmetic { precision: 32, kind: 0, .. }));
        assert!(matches!(decode_a64(0x1004, 0x1E65_3883).unwrap().op,
            Operation::FpArithmetic { precision: 64, kind: 1, .. }));
        assert!(matches!(decode_a64(0x1008, 0x1E28_08E6).unwrap().op,
            Operation::FpArithmetic { precision: 32, kind: 2, .. }));
        assert!(matches!(decode_a64(0x100C, 0x1E6B_1949).unwrap().op,
            Operation::FpArithmetic { precision: 64, kind: 3, .. }));
        assert!(matches!(decode_a64(0x1010, 0xC85F_7C01).unwrap().op,
            Operation::ExclusiveLoad { acquire: false, size: 3, .. }));
        assert!(matches!(decode_a64(0x1014, 0xC85F_FC01).unwrap().op,
            Operation::ExclusiveLoad { acquire: true, size: 3, .. }));
        assert!(matches!(decode_a64(0x1018, 0xC802_7C01).unwrap().op,
            Operation::ExclusiveStore { release: false, size: 3, .. }));
        assert!(matches!(decode_a64(0x101C, 0xC802_FC01).unwrap().op,
            Operation::ExclusiveStore { release: true, size: 3, .. }));
    }

    #[test]
    fn scalar_fp_semantics_match_ieee_values() {
        let instruction = decode_a64(0x1000, 0x1E22_2820).unwrap();
        let block = TranslationBlock { guest_start: 0x1000, instructions: vec![instruction], direct_link_target: None };
        let mut cpu = CpuState::default();
        cpu.pc = 0x1000;
        cpu.v[1][0] = 1.5f32.to_bits() as u64;
        cpu.v[2][0] = 2.25f32.to_bits() as u64;
        let mut memory = GuestMemory::new(0, 0x1000);
        let mut uart = Pl011::default();
        execute_tb(&block, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(f32::from_bits(cpu.v[0][0] as u32), 3.75);
    }

    #[test]
    fn exclusive_load_store_monitor_succeeds_once() {
        let words = [0xC85F_7C01u32, 0x9100_0421, 0xC802_7C02];
        let instructions = words.iter().enumerate()
            .map(|(index, word)| decode_a64(0x1000 + index as u64 * 4, *word).unwrap())
            .collect();
        let block = TranslationBlock { guest_start: 0x1000, instructions, direct_link_target: None };
        let mut cpu = CpuState::default();
        cpu.pc = 0x1000;
        cpu.x[0] = 0x200;
        let mut memory = GuestMemory::new(0, 0x1000);
        memory.store(0x200, 8, 41).unwrap();
        let mut uart = Pl011::default();
        execute_tb(&block, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(memory.load(0x200, 8).unwrap(), 42);
        assert_eq!(cpu.x[2], 0);
        assert!(!cpu.exclusive_valid);
    }

    #[test]
    fn decodes_lse_cas_ldadd_and_swp() {
        assert!(matches!(decode_a64(0x1000, 0xC8A0_7C41).unwrap().op, Operation::AtomicCas { size: 3, rs: 0, rt: 1, rn: 2, acquire: false, release: false }));
        assert!(matches!(decode_a64(0x1004, 0xC8E3_FCA4).unwrap().op, Operation::AtomicCas { acquire: true, release: true, .. }));
        assert!(matches!(decode_a64(0x1008, 0xF826_0107).unwrap().op, Operation::AtomicRmw { kind: 0, rs: 6, rt: 7, rn: 8, .. }));
        assert!(matches!(decode_a64(0x100C, 0xF82C_81CD).unwrap().op, Operation::AtomicRmw { kind: 8, rs: 12, rt: 13, rn: 14, .. }));
        assert!(matches!(decode_a64(0x1010, 0xF8E9_016A).unwrap().op, Operation::AtomicRmw { kind: 0, acquire: true, release: true, .. }));
    }

    #[test]
    fn all_nine_lse_rmw_kinds_have_decode_and_memory_semantics() {
        // 指令编码由 Clang 的 armv8.1-a+lse 汇编器生成。
        let words = [
            (0xF821_0062u32, 0u8), // LDADD
            (0xF821_1062, 1),     // LDCLR
            (0xF821_2062, 2),     // LDEOR
            (0xF821_3062, 3),     // LDSET
            (0xF821_4062, 4),     // LDSMAX
            (0xF821_5062, 5),     // LDSMIN
            (0xF821_6062, 6),     // LDUMAX
            (0xF821_7062, 7),     // LDUMIN
            (0xF821_8062, 8),     // SWP
        ];
        let cases = [
            // kind, initial memory, Rs operand, resulting memory, returned old value
            (0u8, 100u64, 5u64, 105u64, 100u64),                         // LDADD
            (1, 0xFF, 0x0F, 0xF0, 0xFF),                                  // LDCLR
            (2, 0xCC, 0x0F, 0xC3, 0xCC),                                  // LDEOR
            (3, 0xC0, 0x03, 0xC3, 0xC0),                                  // LDSET
            (4, u64::MAX - 2, u64::MAX - 4, u64::MAX - 2, u64::MAX - 2), // LDSMAX: -3 > -5
            (5, u64::MAX - 2, u64::MAX - 4, u64::MAX - 4, u64::MAX - 2), // LDSMIN: -5 < -3
            (6, 0x8000_0000_0000_0000, 0x7FFF_FFFF_FFFF_FFFF, 0x8000_0000_0000_0000, 0x8000_0000_0000_0000), // LDUMAX
            (7, 0x8000_0000_0000_0000, 0x7FFF_FFFF_FFFF_FFFF, 0x7FFF_FFFF_FFFF_FFFF, 0x8000_0000_0000_0000), // LDUMIN
            (8, 12, 5, 5, 12),                                            // SWP
        ];
        for (word, (expected_kind, initial, operand, expected_new, expected_old))
            in words.into_iter().zip(cases.into_iter())
        {
            let decoded = decode_a64(0x6000, word).unwrap();
            assert!(matches!(decoded.op, Operation::AtomicRmw { kind, .. } if kind == expected_kind));
            let block = TranslationBlock { guest_start: 0x6000, instructions: vec![decoded], direct_link_target: None };
            let mut cpu = CpuState::default();
            cpu.pc = 0x6000;
            cpu.x[1] = operand; // Rs operand
            cpu.x[3] = 0x200; // Rn address
            let mut memory = GuestMemory::new(0, 0x1000);
            memory.store(0x200, 8, initial).unwrap();
            let mut uart = Pl011::default();
            execute_tb(&block, &mut cpu, &mut memory, &mut uart).unwrap();
            assert_eq!(memory.load(0x200, 8).unwrap(), expected_new, "new value kind={expected_kind}");
            assert_eq!(cpu.x[2], expected_old, "old value kind={expected_kind}");
            assert_eq!(cpu.pc, 0x6004, "PC must advance after atomic kind={expected_kind}");
        }
    }

    #[test]
    fn lse_ldadd_cas_and_swp_update_guest_memory() {
        let mut cpu = CpuState::default();
        let mut memory = GuestMemory::new(0, 0x1000);
        let mut uart = Pl011::default();
        assert!(memory.store(0x200, 40, 0).is_err()); // 非法宽度不得写内存
        memory.store(0x200, 8, 40).unwrap();
        cpu.pc = 0x1000;

        // LDADD x6,x7,[x8]：旧值 40 返回 x7，内存变为 45。
        cpu.x[8] = 0x200; cpu.x[6] = 5;
        let add = decode_a64(0x1000, 0xF826_0107).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1000, instructions: vec![add], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[7], 40); assert_eq!(memory.load(0x200, 8).unwrap(), 45);

        // CAS x0,x1,[x2]：比较 45 成功，内存替换为 77，x0 得到旧值 45。
        cpu.x[2] = 0x200; cpu.x[0] = 45; cpu.x[1] = 77;
        let cas = decode_a64(0x1004, 0xC8A0_7C41).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1004, instructions: vec![cas], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[0], 45); assert_eq!(memory.load(0x200, 8).unwrap(), 77);

        // CAS 失败时不写内存，但仍将观察到的旧值写回 Rs。
        cpu.x[0] = 44; cpu.x[1] = 88;
        let cas_fail = decode_a64(0x1008, 0xC8A0_7C41).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x1008, instructions: vec![cas_fail], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[0], 77); assert_eq!(memory.load(0x200, 8).unwrap(), 77);

        // SWP x12,x13,[x14]：返回旧值并无条件交换。
        cpu.x[14] = 0x200; cpu.x[12] = 99;
        let swp = decode_a64(0x100C, 0xF82C_81CD).unwrap();
        execute_tb(&TranslationBlock { guest_start: 0x100C, instructions: vec![swp], direct_link_target: None }, &mut cpu, &mut memory, &mut uart).unwrap();
        assert_eq!(cpu.x[13], 77); assert_eq!(memory.load(0x200, 8).unwrap(), 99);
    }

    #[test]
    fn system_register_helper_keeps_read_write_state() {
        let mut cpu = CpuState::default();
        cpu.x[0] = 0x1005;
        assert_eq!(unsafe { droidwin_native_sysreg_access(&mut cpu, 0xC600, 0, 0) }, 0);
        cpu.x[1] = 0;
        assert_eq!(unsafe { droidwin_native_sysreg_access(&mut cpu, 0xC600, 1, 1) }, 0);
        assert_eq!(cpu.x[1], 0x1005);
        assert_eq!(unsafe { droidwin_native_sysreg_access(&mut cpu, 0xDEAD, 1, 1) }, 2);
    }

}
