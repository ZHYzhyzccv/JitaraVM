//! 将已解码的 A64 IR 直接降低为宿主 AArch64 指令字。
//!
//! 本模块不生成“跳回 IR dispatcher”的 trampoline。算术、逻辑、常量、分支、标量
//! FP 和屏障都生成真实宿主指令；访存、系统寄存器及单核 exclusive monitor 通过
//! 狭窄的 C ABI 语义 helper 访问 Rust 所管理的 guest 状态。未覆盖 IR 返回错误，
//! 上层可选择原有 execute_tb 解释器作为 fallback。

use crate::translator::{CpuState, Operation, TranslationBlock};
use std::mem::offset_of;

/// 指向一条静态 guest 分支目标的机器码 literal。code_cache 在编译时将 literal
/// 回填为稳定 LinkCell 地址，运行时只需原子更新 LinkCell 即可完成 link/unlink。
#[derive(Debug, Clone, Copy)]
pub struct LinkPatch { pub target_pc: u64, pub literal_word_index: usize }

#[derive(Debug, Clone)]
pub struct LoweredBlock { pub words: Vec<u32>, pub links: Vec<LinkPatch> }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoweringError {
    Unsupported(&'static str),
    InvalidEncoding(&'static str),
    CodeTooLarge,
}

impl std::fmt::Display for LoweringError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(s) => write!(f, "native lowering fallback: {s}"),
            Self::InvalidEncoding(s) => write!(f, "native lowering rejected IR: {s}"),
            Self::CodeTooLarge => write!(f, "native TB exceeds code-cache limit"),
        }
    }
}
impl std::error::Error for LoweringError {}

const X_CPU: u8 = 19;
const X_MEM: u8 = 20;
const X_UART: u8 = 21;
const X_A: u8 = 9;
const X_B: u8 = 10;
const X_R: u8 = 11;
const X_TMP: u8 = 16;
const X_HELPER: u8 = 17;

#[derive(Default)]
struct Emitter {
    words: Vec<u32>,
    error_branches: Vec<usize>,
    zero_error_branches: Vec<usize>,
    link_literals: Vec<(usize, u64, u8)>,
    epilogue_branches: Vec<usize>,
    budget_branches: Vec<usize>,
    /// 仅当 TB 真的读写 V0-V31 时才将 guest vector bank 装入宿主 Q 寄存器。
    vector_state_live: bool,
}

impl Emitter {
    fn emit(&mut self, word: u32) { self.words.push(word); }
    fn pos(&self) -> usize { self.words.len() }

    fn mov_reg(&mut self, rd: u8, rn: u8, is64: bool) {
        let base = if is64 { 0xAA00_03E0 } else { 0x2A00_03E0 };
        self.emit(base | ((rn as u32) << 16) | rd as u32);
    }

    fn mov_const(&mut self, rd: u8, value: u64, is64: bool) {
        let parts = if is64 { 4 } else { 2 };
        let mut emitted = false;
        for hw in 0..parts {
            let part = ((value >> (hw * 16)) & 0xFFFF) as u16;
            if part != 0 || !emitted || (0..hw).any(|lower| ((value >> (lower * 16)) & 0xFFFF) != 0) {
                let base = if hw == 0 && !emitted {
                    if is64 { 0xD280_0000 } else { 0x5280_0000 }
                } else if is64 { 0xF280_0000 } else { 0x7280_0000 };
                self.emit(base | ((hw as u32) << 21) | ((part as u32) << 5) | rd as u32);
                emitted = true;
            }
        }
    }

    fn ldr_x(&mut self, rt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 8 != 0 || byte_offset / 8 > 4095 { return Err(LoweringError::InvalidEncoding("LDR X offset out of range")); }
        self.emit(0xF940_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | rt as u32);
        Ok(())
    }
    fn str_x(&mut self, rt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 8 != 0 || byte_offset / 8 > 4095 { return Err(LoweringError::InvalidEncoding("STR X offset out of range")); }
        self.emit(0xF900_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | rt as u32);
        Ok(())
    }
    fn ldr_w(&mut self, rt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 4 != 0 || byte_offset / 4 > 4095 { return Err(LoweringError::InvalidEncoding("LDR W offset out of range")); }
        self.emit(0xB940_0000 | (((byte_offset / 4) as u32) << 10) | ((rn as u32) << 5) | rt as u32);
        Ok(())
    }
    fn str_w(&mut self, rt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 4 != 0 || byte_offset / 4 > 4095 { return Err(LoweringError::InvalidEncoding("STR W offset out of range")); }
        self.emit(0xB900_0000 | (((byte_offset / 4) as u32) << 10) | ((rn as u32) << 5) | rt as u32);
        Ok(())
    }
    fn ldr_d(&mut self, vt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 8 != 0 || byte_offset / 8 > 4095 { return Err(LoweringError::InvalidEncoding("LDR D offset out of range")); }
        self.emit(0xFD40_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | vt as u32);
        Ok(())
    }
    fn str_d(&mut self, vt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 8 != 0 || byte_offset / 8 > 4095 { return Err(LoweringError::InvalidEncoding("STR D offset out of range")); }
        self.emit(0xFD00_0000 | (((byte_offset / 8) as u32) << 10) | ((rn as u32) << 5) | vt as u32);
        Ok(())
    }
    fn ldr_q(&mut self, vt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 16 != 0 || byte_offset / 16 > 4095 { return Err(LoweringError::InvalidEncoding("LDR Q offset out of range")); }
        self.emit(0x3DC0_0000 | (((byte_offset / 16) as u32) << 10) | ((rn as u32) << 5) | vt as u32);
        Ok(())
    }
    fn str_q(&mut self, vt: u8, rn: u8, byte_offset: usize) -> Result<(), LoweringError> {
        if byte_offset % 16 != 0 || byte_offset / 16 > 4095 { return Err(LoweringError::InvalidEncoding("STR Q offset out of range")); }
        self.emit(0x3D80_0000 | (((byte_offset / 16) as u32) << 10) | ((rn as u32) << 5) | vt as u32);
        Ok(())
    }

    /// Guest V0-V31 一一映射到 host Q0-Q31。CpuState.v 起始偏移已通过显式 pad
    /// 对齐到 16 字节；使用 X9 作为向量 bank 基址，再按 16 字节步长访问每个槽。
    fn load_vector_state(&mut self) -> Result<(), LoweringError> {
        if !self.vector_state_live { return Ok(()); }
        self.add_imm(X_A, X_CPU, offset_of!(CpuState, v) as u64, false, false, true)?;
        for reg in 0..32u8 { self.ldr_q(reg, X_A, reg as usize * 16)?; }
        Ok(())
    }
    fn spill_vector_state(&mut self) -> Result<(), LoweringError> {
        if !self.vector_state_live { return Ok(()); }
        self.add_imm(X_A, X_CPU, offset_of!(CpuState, v) as u64, false, false, true)?;
        for reg in 0..32u8 { self.str_q(reg, X_A, reg as usize * 16)?; }
        Ok(())
    }
    fn reload_vector_state(&mut self) -> Result<(), LoweringError> { self.load_vector_state() }

    fn save_host_frame(&mut self) -> Result<(), LoweringError> {
        self.emit(0xD101_83FF); // SUB SP,SP,#96，16 字节对齐
        self.str_x(X_CPU, 31, 0)?;
        self.str_x(X_MEM, 31, 8)?;
        self.str_x(X_UART, 31, 16)?;
        self.str_x(30, 31, 24)?;
        for reg in 8..=15u8 { self.str_d(reg, 31, 32 + (reg as usize - 8) * 8)?; }
        Ok(())
    }
    fn restore_host_frame(&mut self) -> Result<(), LoweringError> {
        for reg in 8..=15u8 { self.ldr_d(reg, 31, 32 + (reg as usize - 8) * 8)?; }
        self.ldr_x(X_UART, 31, 16)?;
        self.ldr_x(30, 31, 24)?;
        self.ldr_x(X_MEM, 31, 8)?;
        self.ldr_x(X_CPU, 31, 0)?;
        self.emit(0x9101_83FF); // ADD SP,SP,#96
        Ok(())
    }

    fn read_gpr(&mut self, dst: u8, reg: u8, is64: bool, allow_sp: bool) -> Result<(), LoweringError> {
        if reg == 31 && !allow_sp {
            self.mov_const(dst, 0, true);
            return Ok(());
        }
        let offset = if reg == 31 { offset_of!(CpuState, sp) } else { offset_of!(CpuState, x) + (reg as usize) * 8 };
        if is64 { self.ldr_x(dst, X_CPU, offset) } else { self.ldr_w(dst, X_CPU, offset) }
    }

    fn write_gpr(&mut self, src: u8, reg: u8, is64: bool, allow_sp: bool) -> Result<(), LoweringError> {
        if reg == 31 && !allow_sp { return Ok(()); }
        let offset = if reg == 31 { offset_of!(CpuState, sp) } else { offset_of!(CpuState, x) + (reg as usize) * 8 };
        // 32-bit guest 写入先写 W scratch（其高 32 位被清零），再以 X 写入完整宿主槽。
        if !is64 { /* W 运算天然 zero-extend 到其 X 同名寄存器 */ }
        self.str_x(src, X_CPU, offset)
    }

    fn add_imm(&mut self, rd: u8, rn: u8, immediate: u64, sub: bool, set_flags: bool, is64: bool) -> Result<(), LoweringError> {
        let shifted = immediate >= 4096 && immediate % 4096 == 0 && immediate / 4096 <= 4095;
        let imm12 = if shifted { immediate / 4096 } else { immediate };
        if imm12 > 4095 { return Err(LoweringError::Unsupported("large arithmetic immediate requires constant materialization")); }
        let base = match (is64, sub, set_flags) {
            (true, false, false) => 0x9100_0000, (true, true, false) => 0xD100_0000,
            (true, false, true) => 0xB100_0000, (true, true, true) => 0xF100_0000,
            (false, false, false) => 0x1100_0000, (false, true, false) => 0x5100_0000,
            (false, false, true) => 0x3100_0000, (false, true, true) => 0x7100_0000,
        };
        self.emit(base | ((shifted as u32) << 22) | ((imm12 as u32) << 10) | ((rn as u32) << 5) | rd as u32);
        Ok(())
    }

    fn addsub_reg(&mut self, rd: u8, rn: u8, rm: u8, shift: u8, amount: u8, sub: bool, set_flags: bool, is64: bool) -> Result<(), LoweringError> {
        if shift > 3 || amount >= if is64 { 64 } else { 32 } { return Err(LoweringError::InvalidEncoding("shifted register amount out of range")); }
        let base = match (is64, sub, set_flags) {
            (true, false, false) => 0x8B00_0000, (true, true, false) => 0xCB00_0000,
            (true, false, true) => 0xAB00_0000, (true, true, true) => 0xEB00_0000,
            (false, false, false) => 0x0B00_0000, (false, true, false) => 0x4B00_0000,
            (false, false, true) => 0x2B00_0000, (false, true, true) => 0x6B00_0000,
        };
        self.emit(base | ((rm as u32) << 16) | ((shift as u32) << 22) | ((amount as u32) << 10) | ((rn as u32) << 5) | rd as u32);
        Ok(())
    }

    fn logical_reg(&mut self, rd: u8, rn: u8, rm: u8, opc: u8, invert_rm: bool, shift: u8, amount: u8, is64: bool) -> Result<(), LoweringError> {
        if opc > 3 || shift > 3 || amount >= if is64 { 64 } else { 32 } { return Err(LoweringError::InvalidEncoding("logical shifted-register fields invalid")); }
        let bases64 = [0x8A00_0000, 0xAA00_0000, 0xCA00_0000, 0xEA00_0000];
        let bases32 = [0x0A00_0000, 0x2A00_0000, 0x4A00_0000, 0x6A00_0000];
        let base = if is64 { bases64[opc as usize] } else { bases32[opc as usize] };
        self.emit(base | ((invert_rm as u32) << 21) | ((rm as u32) << 16) | ((shift as u32) << 22) | ((amount as u32) << 10) | ((rn as u32) << 5) | rd as u32);
        Ok(())
    }

    fn mov_nzcv_from_cpu(&mut self) -> Result<(), LoweringError> {
        self.ldr_w(X_TMP, X_CPU, offset_of!(CpuState, nzcv))?;
        self.emit(0xD51B_4200 | X_TMP as u32); // MSR NZCV,X16
        Ok(())
    }
    fn save_nzcv_to_cpu(&mut self) -> Result<(), LoweringError> {
        self.emit(0xD53B_4200 | X_TMP as u32); // MRS X16,NZCV
        self.str_w(X_TMP, X_CPU, offset_of!(CpuState, nzcv))
    }

    fn branch_to_error(&mut self) { self.error_branches.push(self.pos()); self.emit(0x3500_0000); }
    fn branch_if_zero_x0_to_error(&mut self) { self.zero_error_branches.push(self.pos()); self.emit(0xB400_0000); }

    /// 把 guest 地址解析为经过边界检查的宿主 RAM 指针。写访问会先标记 SMC 页，
    /// 随后的 Q/LD1/ST1 指令直接由 host SIMD 单元执行，不经 Rust data-copy helper。
    fn call_guest_vector_memory_pointer(&mut self, rn: u8, offset: u64, size: usize, write: bool) -> Result<(), LoweringError> {
        self.read_gpr(X_A, rn, true, true)?;
        if offset != 0 {
            if offset <= 4095 { self.add_imm(X_A, X_A, offset, false, false, true)?; }
            else { self.mov_const(X_B, offset, true); self.addsub_reg(X_A, X_A, X_B, 0, 0, false, false, true)?; }
        }
        self.mov_reg(0, X_MEM, true);
        self.mov_reg(1, X_A, true);
        self.mov_const(2, size as u64, true);
        self.mov_const(3, write as u64, false);
        self.call_abs(crate::translator::droidwin_native_guest_mem_ptr as *const () as u64);
        self.branch_if_zero_x0_to_error();
        Ok(())
    }

    fn call_abs(&mut self, address: u64) {
        // AAPCS64 helper 可破坏 v0-v7/v16-v31；先把 guest Q 寄存器落到 CpuState，
        // helper 返回后恢复，从而允许一个 TB 混合 SIMD 与访存/原子操作。
        let _ = self.spill_vector_state();
        self.mov_const(X_HELPER, address, true);
        self.emit(0xD63F_0000 | ((X_HELPER as u32) << 5)); // BLR X17
        let _ = self.reload_vector_state();
    }

    fn call_memory_helper(&mut self, pc: u64, address_reg: u8, packed: u64, writeback_reg: Option<u8>) {
        self.mov_reg(0, X_CPU, true);
        self.mov_reg(1, X_MEM, true);
        self.mov_reg(2, X_UART, true);
        self.mov_const(3, pc, true);
        self.mov_reg(4, address_reg, true);
        self.mov_const(5, packed, true);
        if let Some(reg) = writeback_reg { self.mov_reg(6, reg, true); } else { self.mov_const(6, 0, true); }
        self.call_abs(crate::translator::droidwin_native_mem_access as *const () as u64);
        self.branch_to_error();
    }

    fn call_exclusive_helper(&mut self, pc: u64, address_reg: u8, packed: u64) {
        self.mov_reg(0, X_CPU, true);
        self.mov_reg(1, X_MEM, true);
        self.mov_reg(2, X_UART, true);
        self.mov_const(3, pc, true);
        self.mov_reg(4, address_reg, true);
        self.mov_const(5, packed, true);
        self.call_abs(crate::translator::droidwin_native_exclusive_access as *const () as u64);
        self.branch_to_error();
    }

    fn call_atomic_helper(&mut self, pc: u64, address_reg: u8, packed: u64) {
        self.mov_reg(0, X_CPU, true);
        self.mov_reg(1, X_MEM, true);
        self.mov_reg(2, X_UART, true);
        self.mov_const(3, pc, true);
        self.mov_reg(4, address_reg, true);
        self.mov_const(5, packed, true);
        self.call_abs(crate::translator::droidwin_native_atomic_access as *const () as u64);
        self.branch_to_error();
    }

    fn ldr_link_cell(&mut self, target_pc: u64, register: u8) {
        let instruction_index = self.pos();
        self.emit(0x5800_0000 | register as u32); // LDR Xregister, literal (offset patched after pool)
        self.link_literals.push((instruction_index, target_pc, register));
        self.emit(0xC8DF_FC00 | ((register as u32) << 5) | register as u32); // LDAR Xreg,[Xreg]：与 release publish 配对
    }

    fn increment_chain_count(&mut self) -> Result<(), LoweringError> {
        self.ldr_x(X_A, X_CPU, offset_of!(CpuState, native_chain_count))?;
        self.add_imm(X_A, X_A, 1, false, false, true)?;
        self.str_x(X_A, X_CPU, offset_of!(CpuState, native_chain_count))
    }

    fn increment_indirect_chain_count(&mut self) -> Result<(), LoweringError> {
        self.increment_chain_count()?;
        self.ldr_x(X_A, X_CPU, offset_of!(CpuState, native_indirect_chain_count))?;
        self.add_imm(X_A, X_A, 1, false, false, true)?;
        self.str_x(X_A, X_CPU, offset_of!(CpuState, native_indirect_chain_count))
    }

    /// 静态目标边：link cell 为 0 时退回 Rust runner 等目标 TB 编译；回填后
    /// 直接 tail-branch 到目标 TB 入口，不在每个 TB 之间回到调度循环。
    fn emit_link_tail(&mut self, target_pc: u64) -> Result<(), LoweringError> {
        self.ldr_link_cell(target_pc, X_TMP);
        let cbz_site = self.pos();
        self.emit(0xB400_0010); // CBZ X16, fallback (imm patched below)
        self.increment_chain_count()?;
        self.spill_vector_state()?;
        self.mov_reg(0, X_CPU, true);
        self.mov_reg(1, X_MEM, true);
        self.mov_reg(2, X_UART, true);
        self.restore_host_frame()?;
        self.emit(0xD61F_0200); // BR X16: direct native TB chain
        let fallback = self.pos();
        let delta = fallback as i64 - cbz_site as i64;
        self.words[cbz_site] = 0xB400_0010 | (((delta as u32) & 0x7FFFF) << 5);
        let branch = self.pos();
        self.emit(0x1400_0000); // B shared epilogue
        self.epilogue_branches.push(branch);
        Ok(())
    }

    fn emit_conditional_link_tail(&mut self, target_pc: u64, fallthrough_pc: u64, cond: u8) -> Result<(), LoweringError> {
        self.ldr_link_cell(target_pc, X_TMP);
        self.ldr_link_cell(fallthrough_pc, X_HELPER);
        // 条件码在分支前由 guest NZCV/CMP/TBZ 测试产生；以下指令不改 flags。
        self.emit(0x9A80_0000 | ((X_HELPER as u32) << 16) | ((cond as u32) << 12) |
                  ((X_TMP as u32) << 5) | X_TMP as u32); // CSEL X16,X16,X17,cond
        let cbz_site = self.pos();
        self.emit(0xB400_0010); // CBZ X16,fallback
        self.increment_chain_count()?;
        self.spill_vector_state()?;
        self.mov_reg(0, X_CPU, true);
        self.mov_reg(1, X_MEM, true);
        self.mov_reg(2, X_UART, true);
        self.restore_host_frame()?;
        self.emit(0xD61F_0200); // BR X16
        let fallback = self.pos();
        let delta = fallback as i64 - cbz_site as i64;
        self.words[cbz_site] = 0xB400_0010 | (((delta as u32) & 0x7FFFF) << 5);
        let branch = self.pos();
        self.emit(0x1400_0000);
        self.epilogue_branches.push(branch);
        Ok(())
    }

    /// 动态目标（BLR/BR/RET）通过固定大小的 direct-mapped guest-PC 表查找。
    /// 命中后从生成代码直接 BR 到目标 TB；未命中则写好 guest PC 并返回 runner 翻译。
    fn emit_indirect_link_tail(&mut self) -> Result<(), LoweringError> {
        self.str_x(X_A, X_CPU, offset_of!(CpuState, pc))?;
        self.ldr_x(X_TMP, X_CPU, offset_of!(CpuState, native_dispatch_table))?;
        let table_missing = self.pos();
        self.emit(0xB400_0010); // CBZ X16,fallback
        self.emit(0xD342_FD2B); // LSR X11,X9,#2 (A64 instruction addresses are 4-byte aligned)
        self.emit(0xD281_FFEA); // MOV X10,#4095 (4096-entry table mask)
        self.emit(0x8A0A_016B); // AND X11,X11,X10
        self.emit(0x8B0B_1210); // ADD X16,X16,X11,LSL #4 (16-byte DispatchSlot)
        self.emit(0xC8DF_FE0A); // LDAR X10,[X16] guest_pc
        self.emit(0xEB09_015F); // CMP X10,X9
        let pc_mismatch = self.pos();
        self.emit(0x5400_0001); // B.NE fallback
        self.emit(0x9100_2210); // ADD X16,X16,#8 (entry pointer)
        self.emit(0xC8DF_FE10); // LDAR X16,[X16]
        let entry_missing = self.pos();
        self.emit(0xB400_0010); // CBZ X16,fallback
        self.increment_indirect_chain_count()?;
        self.spill_vector_state()?;
        self.mov_reg(0, X_CPU, true);
        self.mov_reg(1, X_MEM, true);
        self.mov_reg(2, X_UART, true);
        self.restore_host_frame()?;
        self.emit(0xD61F_0200); // BR X16：直接跳入 native callee/return TB

        let fallback = self.pos();
        for site in [table_missing, entry_missing] {
            let delta = fallback as i64 - site as i64;
            if !(-262_144..=262_143).contains(&delta) { return Err(LoweringError::CodeTooLarge); }
            self.words[site] = 0xB400_0010 | (((delta as u32) & 0x7_FFFF) << 5);
        }
        let delta = fallback as i64 - pc_mismatch as i64;
        if !(-262_144..=262_143).contains(&delta) { return Err(LoweringError::CodeTooLarge); }
        self.words[pc_mismatch] = 0x5400_0001 | (((delta as u32) & 0x7_FFFF) << 5);
        let to_epilogue = self.pos();
        self.emit(0x1400_0000);
        self.epilogue_branches.push(to_epilogue);
        Ok(())
    }

    fn write_pc(&mut self, value: u64) -> Result<(), LoweringError> {
        self.mov_const(X_A, value, true);
        self.str_x(X_A, X_CPU, offset_of!(CpuState, pc))
    }


    fn lower_one(&mut self, pc: u64, op: Operation) -> Result<bool, LoweringError> {
        // 返回 true 表示此操作已经终止当前 TB 的控制流。
        match op {
            Operation::LoadImm { rd, value } => {
                self.mov_const(X_A, value, true);
                self.write_gpr(X_A, rd, true, false)?;
            }
            Operation::MoveWide { sf, kind, rd, imm, shift } => {
                if shift % 16 != 0 || shift > if sf { 48 } else { 16 } { return Err(LoweringError::InvalidEncoding("MOVW shift invalid")); }
                if kind == 3 {
                    self.read_gpr(X_A, rd, sf, false)?;
                    let base = if sf { 0xF280_0000 } else { 0x7280_0000 };
                    self.emit(base | (((shift / 16) as u32) << 21) | ((imm as u32) << 5) | X_A as u32);
                } else if kind == 0 || kind == 2 {
                    let base = match (sf, kind) { (true, 0) => 0x9280_0000, (true, 2) => 0xD280_0000, (false, 0) => 0x1280_0000, _ => 0x5280_0000 };
                    self.emit(base | (((shift / 16) as u32) << 21) | ((imm as u32) << 5) | X_A as u32);
                } else { return Err(LoweringError::Unsupported("reserved MOVW opcode")); }
                self.write_gpr(X_A, rd, sf, false)?;
            }
            Operation::AddSubImm { sf, sub, set_flags, rd, rn, imm } => {
                self.read_gpr(X_A, rn, sf, true)?;
                if imm <= 4095 || (imm % 4096 == 0 && imm / 4096 <= 4095) {
                    self.add_imm(X_A, X_A, imm, sub, set_flags, sf)?;
                } else {
                    self.mov_const(X_B, imm, true);
                    self.addsub_reg(X_A, X_A, X_B, 0, 0, sub, set_flags, sf)?;
                }
                if set_flags { self.save_nzcv_to_cpu()?; }
                self.write_gpr(X_A, rd, sf, !set_flags)?;
            }
            Operation::AddSubReg { sf, sub, set_flags, rd, rn, rm, shift, amount } => {
                self.read_gpr(X_A, rn, sf, false)?;
                self.read_gpr(X_B, rm, sf, false)?;
                self.addsub_reg(X_R, X_A, X_B, shift, amount, sub, set_flags, sf)?;
                if set_flags { self.save_nzcv_to_cpu()?; }
                self.write_gpr(X_R, rd, sf, false)?;
            }
            Operation::LogicalReg { sf, opc, invert_rm, rd, rn, rm, shift, amount } => {
                self.read_gpr(X_A, rn, sf, false)?;
                self.read_gpr(X_B, rm, sf, false)?;
                self.logical_reg(X_R, X_A, X_B, opc, invert_rm, shift, amount, sf)?;
                if opc == 3 { self.save_nzcv_to_cpu()?; }
                self.write_gpr(X_R, rd, sf, false)?;
            }
            Operation::LogicalImm { sf, opc, rd, rn, mask } => {
                self.read_gpr(X_A, rn, sf, false)?;
                self.mov_const(X_B, mask, sf);
                self.logical_reg(X_R, X_A, X_B, opc, false, 0, 0, sf)?;
                if opc == 3 { self.save_nzcv_to_cpu()?; }
                self.write_gpr(X_R, rd, sf, false)?;
            }
            Operation::Adr { page, rd, offset } => {
                let base = if page { pc & !0xFFF } else { pc };
                let delta = if page { offset.wrapping_shl(12) } else { offset };
                self.mov_const(X_A, base.wrapping_add(delta as u64), true);
                self.write_gpr(X_A, rd, true, false)?;
            }
            Operation::FpArithmetic { precision, kind, rd, rn, rm } => {
                // Guest V0-V31 已映射为 host Q0-Q31；直接发射标量 FP A64 指令。
                let fp_base = match (precision, kind) {
                    (32, 0) => 0x1E20_2800, (64, 0) => 0x1E60_2800,
                    (32, 1) => 0x1E20_3800, (64, 1) => 0x1E60_3800,
                    (32, 2) => 0x1E20_0800, (64, 2) => 0x1E60_0800,
                    (32, 3) => 0x1E20_1800, (64, 3) => 0x1E60_1800,
                    _ => return Err(LoweringError::InvalidEncoding("unknown scalar FP operation")),
                };
                self.emit(fp_base | ((rm as u32) << 16) | ((rn as u32) << 5) | rd as u32);
            }
            Operation::AdvSimd { word, kind } => match kind {
                0 => self.emit(word), // 真正的宿主 A64 AdvSIMD 运算/比较/移位/排列指令
                1 => {
                    let source = ((word >> 5) & 31) as u8;
                    let imm5 = ((word >> 16) & 0x1F) as u8;
                    let source_is_64 = imm5 == 8;
                    self.read_gpr(X_A, source, source_is_64, false)?;
                    self.emit((word & !(31 << 5)) | ((X_A as u32) << 5));
                }
                2 => {
                    let destination = (word & 31) as u8;
                    let rewritten = (word & !31) | X_A as u32;
                    self.emit(rewritten); // UMOV W9/X9,Vn.element[index]
                    let imm5 = ((word >> 16) & 0x1F) as u8;
                    self.write_gpr(X_A, destination, imm5.trailing_zeros() == 3, false)?;
                }
                3 => {
                    let rn = ((word >> 5) & 31) as u8;
                    let rt = (word & 31) as u8;
                    let offset = (((word >> 10) & 0xFFF) as u64) * 16;
                    let load = word & 0xFFC0_0000 == 0x3DC0_0000;
                    self.call_guest_vector_memory_pointer(rn, offset, 16, !load)?;
                    // 直接發射 LDR Q/STR Q，使用已检查的 host RAM 地址 X0。
                    let host_word = (word & !((0xFFF << 10) | (31 << 5))) | rt as u32;
                    self.emit(host_word);
                    self.write_pc(pc.wrapping_add(4))?;
                    return Ok(true);
                }
                4 => {
                    let rn = ((word >> 5) & 31) as u8;
                    let count = match (word >> 12) & 0xF {
                        0x7 => 1usize, 0xA | 0x8 => 2usize,
                        0x6 | 0x4 => 3usize, 0x2 | 0x0 => 4usize,
                        _ => return Err(LoweringError::InvalidEncoding("unsupported LDn/STn structure opcode")),
                    };
                    let load = word & (1 << 22) != 0;
                    self.call_guest_vector_memory_pointer(rn, 0, count * 16, !load)?;
                    // Rn 改为 X0，直接执行 guest LD1/2/3/4 或 ST1/2/3/4 的 host 同编码。
                    self.emit((word & !(31 << 5)) | 0);
                    self.write_pc(pc.wrapping_add(4))?;
                    return Ok(true);
                }
                _ => return Err(LoweringError::InvalidEncoding("unknown AdvSIMD lowering kind")),
            },
            Operation::LoadStoreUnsigned { size, load, rt, rn, offset } => {
                self.read_gpr(X_A, rn, true, true)?;
                if offset <= 4095 { self.add_imm(X_B, X_A, offset, false, false, true)?; }
                else { self.mov_const(X_R, offset, true); self.addsub_reg(X_B, X_A, X_R, 0, 0, false, false, true)?; }
                let packed = (size as u64) | ((load as u64) << 2) | ((rt as u64) << 3) | ((rn as u64) << 8);
                self.call_memory_helper(pc, X_B, packed, None);
                // guest RAM store 可能命中已翻译代码页。与解释器保持相同语义：
                // 在执行下一条 guest 指令前退出 TB，让 runner 先完成 SMC 去链化和重译。
                if !load {
                    self.write_pc(pc.wrapping_add(4))?;
                    return Ok(true);
                }
            }
            Operation::LoadStoreUnscaled { size, load, rt, rn, offset, mode } => {
                self.read_gpr(X_A, rn, true, true)?;
                let writeback = mode == 1 || mode == 3;
                let address_reg = if mode == 1 { X_A } else { X_B };
                if mode != 1 {
                    let magnitude = offset.unsigned_abs();
                    if magnitude <= 4095 { self.add_imm(X_B, X_A, magnitude, offset < 0, false, true)?; }
                    else { self.mov_const(X_R, magnitude, true); self.addsub_reg(X_B, X_A, X_R, 0, 0, offset < 0, false, true)?; }
                }
                if writeback && mode == 1 {
                    let magnitude = offset.unsigned_abs();
                    if magnitude <= 4095 { self.add_imm(X_R, X_A, magnitude, offset < 0, false, true)?; }
                    else { self.mov_const(X_R, magnitude, true); self.addsub_reg(X_R, X_A, X_R, 0, 0, offset < 0, false, true)?; }
                } else if writeback { self.mov_reg(X_R, X_B, true); }
                let packed = (size as u64) | ((load as u64) << 2) | ((rt as u64) << 3) | ((rn as u64) << 8) | ((writeback as u64) << 13);
                self.call_memory_helper(pc, address_reg, packed, if writeback { Some(X_R) } else { None });
                if !load {
                    self.write_pc(pc.wrapping_add(4))?;
                    return Ok(true);
                }
            }
            Operation::ExclusiveLoad { acquire, size, rt, rn } => {
                self.read_gpr(X_A, rn, true, true)?;
                let packed = size as u64 | (1 << 2) | ((rt as u64) << 3) | ((acquire as u64) << 18);
                self.call_exclusive_helper(pc, X_A, packed);
            }
            Operation::ExclusiveStore { release, size, rs, rt, rn } => {
                self.read_gpr(X_A, rn, true, true)?;
                let packed = size as u64 | ((rt as u64) << 3) | ((rs as u64) << 8) | ((release as u64) << 18);
                self.call_exclusive_helper(pc, X_A, packed);
                self.write_pc(pc.wrapping_add(4))?;
                return Ok(true);
            }
            Operation::AtomicRmw { acquire, release, size, kind, rs, rt, rn } => {
                self.read_gpr(X_A, rn, true, true)?;
                let packed = (size as u64) | ((kind as u64) << 2) | ((rs as u64) << 6) |
                    ((rt as u64) << 11) | ((acquire as u64) << 16) | ((release as u64) << 17);
                self.call_atomic_helper(pc, X_A, packed);
                // 原子指令结束当前 TB，但下一条 guest 指令必须从 PC+4 继续。
                self.write_pc(pc.wrapping_add(4))?;
                return Ok(true);
            }
            Operation::AtomicCas { acquire, release, size, rs, rt, rn } => {
                self.read_gpr(X_A, rn, true, true)?;
                let packed = (size as u64) | ((rs as u64) << 6) | ((rt as u64) << 11) |
                    ((acquire as u64) << 16) | ((release as u64) << 17) | (1 << 18);
                self.call_atomic_helper(pc, X_A, packed);
                self.write_pc(pc.wrapping_add(4))?;
                return Ok(true);
            }
            Operation::SystemReg { read, rt, key } => {
                self.mov_reg(0, X_CPU, true);
                self.mov_const(1, key as u64, false);
                self.mov_const(2, rt as u64, false);
                self.mov_const(3, read as u64, false);
                self.call_abs(crate::translator::droidwin_native_sysreg_access as *const () as u64);
                self.branch_to_error();
            }
            Operation::Branch { offset, link } => {
                if link { self.mov_const(X_A, pc.wrapping_add(4), true); self.str_x(X_A, X_CPU, offset_of!(CpuState, x) + 30 * 8)?; }
                let target = (pc as i64).wrapping_add(offset) as u64;
                self.write_pc(target)?;
                self.emit_link_tail(target)?;
                return Ok(true);
            }
            Operation::BranchCond { offset, cond } => {
                // AAPCS64 helper 调用会破坏宿主 NZCV；分支前从 guest PSTATE 恢复。
                self.mov_nzcv_from_cpu()?;
                let target = (pc as i64).wrapping_add(offset) as u64;
                let fallthrough = pc.wrapping_add(4);
                self.mov_const(X_A, target, true);
                self.mov_const(X_B, fallthrough, true);
                self.emit(0x9A80_0000 | ((X_B as u32) << 16) | ((cond as u32) << 12) | ((X_A as u32) << 5) | X_R as u32); // CSEL X11,X9,X10,cond
                self.str_x(X_R, X_CPU, offset_of!(CpuState, pc))?;
                self.emit_conditional_link_tail(target, fallthrough, cond)?;
                return Ok(true);
            }
            Operation::CompareBranch { sf, nonzero, rt, offset } => {
                self.read_gpr(X_A, rt, sf, false)?;
                let compare = (if sf { 0xF100_001F } else { 0x7100_001F }) | ((X_A as u32) << 5);
                self.emit(compare); // SUBS WZR/XZR,Ws/Xs,#0
                self.mov_const(X_B, (pc as i64).wrapping_add(offset) as u64, true);
                self.mov_const(X_R, pc.wrapping_add(4), true);
                let cond = if nonzero { 1u32 } else { 0u32 };
                self.emit(0x9A80_0000 | ((X_R as u32) << 16) | (cond << 12) | ((X_B as u32) << 5) | X_A as u32);
                self.str_x(X_A, X_CPU, offset_of!(CpuState, pc))?;
                self.emit_conditional_link_tail((pc as i64).wrapping_add(offset) as u64, pc.wrapping_add(4), cond as u8)?;
                return Ok(true);
            }
            Operation::TestBranch { nonzero, rt, bit, offset } => {
                self.read_gpr(X_A, rt, true, false)?;
                self.mov_const(X_B, 1u64.checked_shl(bit as u32).unwrap_or(0), true);
                self.logical_reg(X_R, X_A, X_B, 3, false, 0, 0, true)?; // ANDS X11,X9,X10
                // TBZ/TBNZ 不修改 guest NZCV；这里只使用宿主标志选择目标，不写回 CpuState。
                self.mov_const(X_B, (pc as i64).wrapping_add(offset) as u64, true);
                self.mov_const(X_A, pc.wrapping_add(4), true);
                let cond = if nonzero { 1u32 } else { 0u32 };
                self.emit(0x9A80_0000 | ((X_A as u32) << 16) | (cond << 12) | ((X_B as u32) << 5) | X_R as u32);
                self.str_x(X_R, X_CPU, offset_of!(CpuState, pc))?;
                self.emit_conditional_link_tail((pc as i64).wrapping_add(offset) as u64, pc.wrapping_add(4), cond as u8)?;
                return Ok(true);
            }
            Operation::BranchReg { kind, rn } => {
                self.read_gpr(X_A, rn, true, false)?;
                if kind == 2 { // BLR：先写 X30=PC+4，再查 native dispatch table。
                    self.mov_const(X_B, pc.wrapping_add(4), true);
                    self.str_x(X_B, X_CPU, offset_of!(CpuState, x) + 30 * 8)?;
                }
                // BR/BLR/RET 都走动态查表；RET 的目标通常是 BL/BLR 写入的 X30。
                self.emit_indirect_link_tail()?;
                return Ok(true);
            }
            Operation::Barrier { kind, option } => {
                let base = match kind { 0 => 0xD503_30BF, 1 => 0xD503_309F, 2 => 0xD503_30DF, _ => return Err(LoweringError::InvalidEncoding("unknown barrier kind")) };
                self.emit(base | ((option as u32) << 8));
            }
            Operation::Hint { kind } => match kind {
                0 => self.emit(0xD503_201F),
                1 | 2 => {
                    self.mov_const(X_TMP, 1, false);
                    self.emit(0x3900_0000 | ((offset_of!(CpuState, halted) as u32) << 10) | ((X_CPU as u32) << 5) | X_TMP as u32);
                    self.write_pc(pc.wrapping_add(4))?;
                    return Ok(true);
                }
                3 => self.emit(0xD503_209F),
                4 => self.emit(0xD503_20BF),
                _ => return Err(LoweringError::InvalidEncoding("unknown hint")),
            },
            Operation::Exception(_) | Operation::ExceptionReturn | Operation::TlbInvalidate { .. } => {
                return Err(LoweringError::Unsupported("guest exception/TLBI semantics require the machine CPU path"));
            }
        }
        Ok(false)
    }
}

/// 生成带 link-cell literal 的宿主 AArch64 函数。分支目标未编译时 link cell 为 0，
/// 该次返回到 runner 编译目标；目标生成后回填 cell，后续执行从源 TB 尾跳转目标 TB。
pub fn lower_block_with_links(tb: &TranslationBlock) -> Result<LoweredBlock, LoweringError> {
    if tb.instructions.is_empty() { return Err(LoweringError::InvalidEncoding("empty translation block")); }
    let mut e = Emitter::default();
    e.vector_state_live = tb.instructions.iter().any(|instruction| matches!(
        instruction.op,
        Operation::FpArithmetic { .. } | Operation::AdvSimd { .. }
    ));
    e.save_host_frame()?;
    e.mov_reg(X_CPU, 0, true);
    e.mov_reg(X_MEM, 1, true);
    e.mov_reg(X_UART, 2, true);
    e.mov_nzcv_from_cpu()?;
    e.load_vector_state()?;

    let mut terminated = false;
    for insn in &tb.instructions {
        e.mov_const(X_TMP, insn.pc, true);
        e.str_x(X_TMP, X_CPU, offset_of!(CpuState, pc))?;
        e.ldr_x(X_A, X_CPU, offset_of!(CpuState, instruction_count))?;
        e.add_imm(X_A, X_A, 1, false, false, true)?;
        e.str_x(X_A, X_CPU, offset_of!(CpuState, instruction_count))?;
        // TB chaining 不能绕过 guest 指令预算；到限额时从当前 TB 返回宿主。
        e.ldr_x(X_A, X_CPU, offset_of!(CpuState, instruction_count))?;
        e.ldr_x(X_B, X_CPU, offset_of!(CpuState, instruction_budget))?;
        e.emit(0xEB00_001F | ((X_B as u32) << 16) | ((X_A as u32) << 5)); // SUBS XZR,X9,X10
        let budget_branch = e.pos();
        e.emit(0x5400_0008); // B.HI budget-exit，立即数稍后回填
        e.budget_branches.push(budget_branch);
        // 预算比较使用 SUBS，会覆盖宿主 NZCV；未超预算时恢复 guest flags，
        // 否则后续 B.cond/条件选择将错误地读取预算比较结果。
        e.mov_nzcv_from_cpu()?;
        if e.lower_one(insn.pc, insn.op)? { terminated = true; break; }
    }
    if !terminated {
        let next_pc = tb.instructions.last().unwrap().pc.wrapping_add(4);
        e.write_pc(next_pc)?;
    }
    e.spill_vector_state()?;
    e.mov_const(0, 0, false);
    let normal_branch = e.pos();
    e.emit(0x1400_0000); // B epilogue

    let budget_exit = e.pos();
    e.mov_const(0, 2, false); // runner 识别为 instruction budget reached
    let budget_to_epilogue = e.pos();
    e.emit(0x1400_0000);
    e.epilogue_branches.push(budget_to_epilogue);

    let error_label = e.pos();
    e.mov_const(0, 1, false); // 所有 helper 失败/guest RAM 越界统一返回非零状态
    for branch in e.error_branches.clone() {
        let delta = error_label as i64 - branch as i64;
        if !(-262_144..=262_143).contains(&delta) { return Err(LoweringError::CodeTooLarge); }
        e.words[branch] = 0x3500_0000 | (((delta as u32) & 0x7_FFFF) << 5); // CBNZ W0,error
    }
    for branch in e.zero_error_branches.clone() {
        let delta = error_label as i64 - branch as i64;
        if !(-1_048_576..=1_048_575).contains(&delta) { return Err(LoweringError::CodeTooLarge); }
        e.words[branch] = 0xB400_0000 | (((delta as u32) & 0x7_FFFF) << 5); // CBZ X0,error
    }
    let epilogue = e.pos();
    let normal_delta = epilogue as i64 - normal_branch as i64;
    e.words[normal_branch] = 0x1400_0000 | ((normal_delta as u32) & 0x03FF_FFFF);
    for branch in e.epilogue_branches.clone() {
        let delta = epilogue as i64 - branch as i64;
        if !(-33_554_432..=33_554_431).contains(&delta) { return Err(LoweringError::CodeTooLarge); }
        e.words[branch] = 0x1400_0000 | ((delta as u32) & 0x03FF_FFFF);
    }
    for branch in e.budget_branches.clone() {
        let delta = budget_exit as i64 - branch as i64;
        if !(-262_144..=262_143).contains(&delta) { return Err(LoweringError::CodeTooLarge); }
        e.words[branch] = 0x5400_0008 | (((delta as u32) & 0x7_FFFF) << 5);
    }

    e.spill_vector_state()?;
    e.restore_host_frame()?;
    e.emit(0xD65F_03C0); // RET

    // Literal pool 放在 RET 后，所有 LDR literal 的位移都相对其自身 PC 计算。
    if e.words.len() & 1 != 0 { e.emit(0xD503_201F); }
    let mut links = Vec::with_capacity(e.link_literals.len());
    for (ldr_index, target_pc, register) in e.link_literals.clone() {
        let literal_index = e.words.len();
        let delta = literal_index as i64 - ldr_index as i64;
        if !(-262_144..=262_143).contains(&delta) { return Err(LoweringError::CodeTooLarge); }
        e.words[ldr_index] = 0x5800_0000 | (((delta as u32) & 0x7_FFFF) << 5) | register as u32;
        e.words.push(0);
        e.words.push(0);
        links.push(LinkPatch { target_pc, literal_word_index: literal_index });
    }
    if e.words.len() > 8192 { return Err(LoweringError::CodeTooLarge); }
    Ok(LoweredBlock { words: e.words, links })
}

/// 兼容纯指令编码测试的简化入口；实际 code cache 使用 lower_block_with_links。
pub fn lower_block(tb: &TranslationBlock) -> Result<Vec<u32>, LoweringError> {
    Ok(lower_block_with_links(tb)?.words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translator::{decode_a64, TranslationBlock};

    #[test]
    fn lowers_integer_alu_to_real_a64_words_without_dispatcher() {
        let ops = [0xD280_0020u32, 0x9100_0400, 0xF100_0421, 0x54FF_FFC1];
        let decoded = ops.iter().enumerate().map(|(i, word)| decode_a64(0x1000 + (i as u64) * 4, *word).unwrap()).collect();
        let tb = TranslationBlock { guest_start: 0x1000, instructions: decoded, direct_link_target: Some(0x1000) };
        let words = lower_block(&tb).unwrap();
        assert!(words.contains(&0x9100_0529)); // ADD X9,X9,#1
        assert!(words.contains(&0xF100_0529)); // SUBS X9,X9,#1
        assert!(!words.iter().any(|word| *word == 0xD61F_0200));
    }

    #[test]
    fn lowers_lse_operation_to_a_native_helper_call_not_interpreter_dispatch() {
        let insn = decode_a64(0x3000, 0xF826_0107).unwrap(); // LDADD x6,x7,[x8]
        let tb = TranslationBlock { guest_start: 0x3000, instructions: vec![insn], direct_link_target: None };
        let words = lower_block(&tb).unwrap();
        // BLR X17 调用窄原子语义 helper；TB 中没有旧版整块解释器 trampoline。
        assert!(words.contains(&(0xD63F_0000 | (17 << 5))));
        assert!(!words.contains(&0xD61F_0200));
    }

    #[test]
    fn lowers_all_nine_lse_rmw_kinds_to_atomic_helper_calls() {
        // 由 Clang --target=aarch64-linux-gnu -march=armv8.1-a+lse 汇编得到。
        let words = [
            0xF821_0062u32, // LDADD x1,x2,[x3]
            0xF821_1062,    // LDCLR
            0xF821_2062,    // LDEOR
            0xF821_3062,    // LDSET
            0xF821_4062,    // LDSMAX
            0xF821_5062,    // LDSMIN
            0xF821_6062,    // LDUMAX
            0xF821_7062,    // LDUMIN
            0xF821_8062,    // SWP
        ];
        for (index, word) in words.iter().enumerate() {
            let insn = decode_a64(0x5000 + index as u64 * 4, *word).unwrap();
            let tb = TranslationBlock {
                guest_start: insn.pc, instructions: vec![insn], direct_link_target: None,
            };
            let emitted = lower_block(&tb).unwrap();
            assert!(emitted.contains(&(0xD63F_0000 | (17 << 5))));
            // 原子指令须在 helper 后把 PC 更新为该 TB 的下一条 guest 指令。
            let next_pc = insn.pc.wrapping_add(4) as u32;
            let pc_movz = 0xD280_0000 | ((next_pc & 0xFFFF) << 5) | 9; // MOVZ X9,#imm16
            assert!(emitted.contains(&pc_movz));
        }
    }

    #[test]
    fn lowers_advsimd_add_to_exact_host_simd_instruction_word() {
        let insn = decode_a64(0x8000, 0x4EA2_8420).unwrap(); // ADD V0.4S,V1.4S,V2.4S
        let tb = TranslationBlock { guest_start: 0x8000, instructions: vec![insn], direct_link_target: None };
        let words = lower_block(&tb).unwrap();
        assert!(words.contains(&0x4EA2_8420), "native vector instruction must be emitted unchanged");
    }

    #[test]
    fn direct_link_uses_acquire_load_of_publishable_link_cell() {
        let insn = decode_a64(0x1010, 0x1400_0004).unwrap();
        let lowered = lower_block_with_links(&TranslationBlock { guest_start: 0x1010, instructions: vec![insn], direct_link_target: Some(0x1020) }).unwrap();
        assert!(lowered.words.contains(&0xC8DF_FE10), "link cell must be loaded with LDAR X16,[X16]");
        assert!(lowered.links.iter().any(|link| link.target_pc == 0x1020));
    }

    #[test]
    fn structure_load_store_checks_guest_range_then_emits_native_simd_opcode() {
        for (word, expected_host_word) in [
            (0x4C40_A020u32, 0x4C40_A000u32), // LD1 {V0,V1},[X0]
            (0x4C00_A040u32, 0x4C00_A000u32), // ST1 {V0,V1},[X0]
        ] {
            let insn = decode_a64(0x8800, word).unwrap();
            let tb = TranslationBlock { guest_start: 0x8800, instructions: vec![insn], direct_link_target: None };
            let words = lower_block(&tb).unwrap();
            assert!(words.contains(&(0xD63F_0000 | (17 << 5))), "guest pointer bounds/SMC check helper");
            assert!(words.contains(&expected_host_word), "the host LD1/ST1 SIMD instruction must execute directly");
        }
    }

    #[test]
    fn native_scalar_store_ends_tb_before_following_guest_instruction() {
        let store = decode_a64(0x2000, 0x3900_0020).unwrap(); // STRB W0,[X1]
        let following = decode_a64(0x2004, 0xD282_4682).unwrap(); // MOVZ X2,#0x1234
        let tb = TranslationBlock { guest_start: 0x2000, instructions: vec![store, following], direct_link_target: None };
        let words = lower_block(&tb).unwrap();
        assert!(words.contains(&0xD284_0089), "PC must advance to 0x2004 before returning to runner");
        assert!(!words.contains(&0xD282_4689), "MOVZ X9,#0x1234 from the following guest instruction must not execute in the stale TB");
    }

    #[test]
    fn lowers_q_and_multi_register_memory_ops_to_native_simd_load_store() {
        let q_load = decode_a64(0x8800, 0x3DC0_0020).unwrap();
        let q_store = decode_a64(0x8804, 0x3D80_0040).unwrap();
        let ld1_two = decode_a64(0x8808, 0x4C40_A020).unwrap();
        let st1_four = decode_a64(0x880C, 0x4C00_20E2).unwrap();
        let q_load_words = lower_block(&TranslationBlock { guest_start: q_load.pc, instructions: vec![q_load], direct_link_target: None }).unwrap();
        let q_store_words = lower_block(&TranslationBlock { guest_start: q_store.pc, instructions: vec![q_store], direct_link_target: None }).unwrap();
        let ld1_words = lower_block(&TranslationBlock { guest_start: ld1_two.pc, instructions: vec![ld1_two], direct_link_target: None }).unwrap();
        let st1_words = lower_block(&TranslationBlock { guest_start: st1_four.pc, instructions: vec![st1_four], direct_link_target: None }).unwrap();
        assert!(q_load_words.contains(&0x3DC0_0000)); // LDR Q0,[X0]
        assert!(q_store_words.contains(&0x3D80_0000)); // STR Q0,[X0]
        assert!(ld1_words.contains(&0x4C40_A000)); // LD1 {V0.16B,V1.16B},[X0]
        assert!(st1_words.contains(&0x4C00_2002)); // ST1 {V2..V5},[X0]
        for words in [&q_load_words, &q_store_words, &ld1_words, &st1_words] {
            assert!(words.iter().any(|word| *word == (0xD63F_0000 | (17 << 5))), "memory bounds/SMC helper must run");
        }
    }

    #[test]
    fn budget_guard_allows_exact_limit_and_restores_guest_nzcv() {
        let insn = decode_a64(0x1000, 0xD503_201F).unwrap();
        let words = lower_block(&TranslationBlock { guest_start: 0x1000, instructions: vec![insn], direct_link_target: None }).unwrap();
        let branch = words.iter().position(|word| *word & 0xFF00_001F == 0x5400_0008).expect("B.HI budget guard");
        let nzcv_load = 0xB940_0000 | (((offset_of!(CpuState, nzcv) / 4) as u32) << 10) | ((X_CPU as u32) << 5) | X_TMP as u32;
        assert_eq!(words[branch + 1], nzcv_load, "restore guest NZCV after the budget comparison");
        assert_eq!(words[branch + 2], 0xD51B_4210, "MSR NZCV,X16 must restore the architectural flags");
        assert!(words.iter().any(|word| *word & 0xFF00_001F == 0x5400_0008), "B.HI allows instruction_count == instruction_budget");
    }

    #[test]
    fn supported_advsimd_integer_fp_shift_compare_and_permutation_words_are_native() {
        // 编码由 Clang AArch64 汇编器生成；所有向量计算均必须原样发射为宿主 SIMD 指令。
        let words = [
            0x4EA2_8420u32, // ADD V0.4S,V1.4S,V2.4S
            0x6EA2_8420,    // SUB
            0x4EA2_9C20,    // MUL
            0x6EA2_8C20,    // CMEQ
            0x4EA2_3420,    // CMGT
            0x4EA2_3C20,    // CMGE
            0x4EA2_0C20,    // SQADD
            0x6EA2_0C20,    // UQADD
            0x4EA2_2C20,    // SQSUB
            0x6EA2_2C20,    // UQSUB
            0x4E22_1C20,    // AND
            0x4EA2_1C20,    // ORR
            0x6E22_1C20,    // EOR
            0x4E62_1C20,    // BIC
            0x4E22_D420,    // FADD
            0x4EA2_D420,    // FSUB
            0x6E22_DC20,    // FMUL
            0x6E22_FC20,    // FDIV
            0x4F23_5420,    // SHL #3
            0x4F3D_0420,    // SSHR #3
            0x6F3D_0420,    // USHR #3
            0x6E02_4020,    // EXT
            0x4E82_2820,    // TRN1
            0x4E82_3820,    // ZIP1
            0x4E82_1820,    // UZP1
            0x4E02_0020,    // TBL
        ];
        for word in words {
            let insn = decode_a64(0x9000, word).unwrap_or_else(|error| panic!("{word:#010x}: {error}"));
            assert!(matches!(insn.op, Operation::AdvSimd { kind: 0, .. }), "{word:#010x}");
            let lowered = lower_block(&TranslationBlock { guest_start: insn.pc, instructions: vec![insn], direct_link_target: None }).unwrap();
            assert!(lowered.contains(&word), "native SIMD encoding {word:#010x} not emitted unchanged");
        }
    }

    #[test]
    fn lowers_umov_to_host_gpr_scratch_and_guest_state_store() {
        let insn = decode_a64(0xA008, 0x0E0C_3C20).unwrap(); // UMOV W0,V1.S[1]
        assert!(matches!(insn.op, Operation::AdvSimd { kind: 2, .. }));
        let lowered = lower_block(&TranslationBlock { guest_start: insn.pc, instructions: vec![insn], direct_link_target: None }).unwrap();
        assert!(lowered.contains(&0x0E0C_3C29), "UMOV destination must be rewritten to W9");
    }

    #[test]
    fn lowers_gpr_duplicate_to_host_advsimd_opcode() {
        let insn = decode_a64(0xA000, 0x4E04_0C8F).unwrap(); // DUP V15.4S,W4
        assert!(matches!(insn.op, Operation::AdvSimd { kind: 1, .. }));
        let lowered = lower_block(&TranslationBlock { guest_start: insn.pc, instructions: vec![insn], direct_link_target: None }).unwrap();
        assert!(lowered.contains(&0x4E04_0D2F), "DUP must be emitted with the guest W source rewritten to the host scratch register W9");
    }

    #[test]
    fn lowers_lane_insert_from_gpr_to_host_advsimd_opcode() {
        let insn = decode_a64(0xA004, 0x4E04_1C8F).unwrap(); // INS V15.S[0],W4
        assert!(matches!(insn.op, Operation::AdvSimd { kind: 1, .. }));
        let lowered = lower_block(&TranslationBlock { guest_start: insn.pc, instructions: vec![insn], direct_link_target: None }).unwrap();
        assert!(lowered.contains(&0x4E04_1D2F), "INS must be emitted with the GPR source rewritten to W9");
    }

    #[test]
    fn conditional_branch_has_patchable_taken_and_fallthrough_edges() {
        let insn = decode_a64(0x2000, 0x5400_0040).unwrap(); // B.EQ 0x2008
        let lowered = lower_block_with_links(&TranslationBlock { guest_start: 0x2000, instructions: vec![insn], direct_link_target: None }).unwrap();
        assert!(lowered.links.iter().any(|link| link.target_pc == 0x2008));
        assert!(lowered.links.iter().any(|link| link.target_pc == 0x2004));
        assert!(lowered.words.contains(&0xC8DF_FE10));
        assert!(lowered.words.iter().any(|word| *word == 0xD61F_0200));
    }

    #[test]
    fn direct_branch_emits_patchable_link_literal() {
        let insn = decode_a64(0x1000, 0x1400_0004).unwrap(); // B 0x1010
        let lowered = lower_block_with_links(&TranslationBlock { guest_start: 0x1000, instructions: vec![insn], direct_link_target: Some(0x1010) }).unwrap();
        assert!(lowered.links.iter().any(|link| link.target_pc == 0x1010));
        assert!(lowered.words.contains(&0xD61F_0200)); // BR X16 native chain
    }

    #[test]
    fn bl_writes_guest_link_register_and_uses_static_link_cell() {
        let insn = decode_a64(0x3000, 0x9400_0004).unwrap(); // BL 0x3010
        let lowered = lower_block_with_links(&TranslationBlock {
            guest_start: 0x3000,
            instructions: vec![insn],
            direct_link_target: Some(0x3010),
        }).unwrap();
        assert!(lowered.links.iter().any(|link| link.target_pc == 0x3010), "BL must own a patchable callee edge");
        assert!(lowered.words.contains(&0xD61F_0200), "warm BL must tail-branch directly to the callee TB");
        assert!(lowered.words.contains(&0xC8DF_FE10), "the static edge must use an acquire load of its LinkCell");
    }

    #[test]
    fn lowers_extended_neon_operations_to_identical_host_simd_words() {
        let words = [
            0x4E01_0C20u32, 0x4E14_1CA4, 0x6E09_4420, 0x6E08_40E6, 0x4E20_1949, 0x6E20_098B, 0x4E20_09CD,
            0x4E91_2A0F, 0x4E94_6A72, 0x4E97_3AD5, 0x4E9A_7B38, 0x4E9D_1B9B, 0x4E80_5BFE,
            0x4E31_B841, 0x4E30_A883, 0x6E30_A8C5, 0x6E30_A885, 0x6E31_A885,
            0x0E2D_C18B, 0x2E30_C1EE, 0x4E42_1420, 0x4EC5_1483, 0x6E48_1CE6, 0x6E4B_3D49,
        ];
        for word in words {
            let insn = decode_a64(0xA000, word).unwrap_or_else(|error| panic!("{word:#010x}: {error}"));
            let lowered = lower_block(&TranslationBlock { guest_start: 0xA000, instructions: vec![insn], direct_link_target: None }).unwrap();
            assert!(lowered.contains(&word), "host code must contain direct SIMD word {word:#010x}");
        }
    }

    #[test]
    fn lowers_ld1_ld2_ld3_ld4_and_stn_with_checked_full_vector_span() {
        let words = [
            0x4C40_7024u32, 0x4C00_7049, // LD1/ST1 1 Q
            0x4C40_A021,                // LD1 2 Q
            0x4C40_603C, 0x4C40_203C,    // LD1 3/4 Q
            0x4C40_802A, 0x4C00_804A,   // LD2/ST2
            0x4C40_402E, 0x4C00_404E,   // LD3/ST3
            0x4C40_0034, 0x4C00_0054,   // LD4/ST4
            0x4C00_A054, 0x4C00_6054, 0x4C00_2054, // ST1 2/3/4 Q
        ];
        for word in words {
            let insn = decode_a64(0xA100, word).unwrap_or_else(|error| panic!("{word:#010x}: {error}"));
            let lowered = lower_block(&TranslationBlock { guest_start: 0xA100, instructions: vec![insn], direct_link_target: None }).unwrap();
            assert!(lowered.contains(&(word & !(31 << 5))), "LDn/STn host opcode must be emitted with checked base X0");
        }
    }

    #[test]
    fn blr_br_ret_emit_dynamic_native_dispatch_and_direct_branch() {
        for word in [0xD63F_0220u32, 0xD61F_0220, 0xD65F_03C0] {
            let insn = decode_a64(0xA200, word).unwrap();
            let lowered = lower_block(&TranslationBlock { guest_start: 0xA200, instructions: vec![insn], direct_link_target: None }).unwrap();
            assert!(lowered.contains(&0xC8DF_FE0A)); // LDAR dispatch guest PC
            assert!(lowered.contains(&0xC8DF_FE10)); // LDAR native entry
            assert!(lowered.contains(&0xD61F_0200)); // BR native target
        }
    }

    #[test]
    fn integer_only_tb_does_not_load_or_spill_vector_register_bank() {
        let insn = decode_a64(0x1000, 0x9100_0400).unwrap(); // ADD X0,X0,#1
        let words = lower_block(&TranslationBlock { guest_start: 0x1000, instructions: vec![insn], direct_link_target: None }).unwrap();
        assert!(!words.iter().any(|word| word & 0xFFC0_0000 == 0x3DC0_0000 || word & 0xFFC0_0000 == 0x3D80_0000),
            "integer-only TB must not load/spill Q0-Q31");
    }

    #[test]
    fn lowers_fp_arithmetic_to_fadd_host_instruction() {
        let insn = decode_a64(0x2000, 0x1E222820).unwrap();
        let tb = TranslationBlock { guest_start: 0x2000, instructions: vec![insn], direct_link_target: None };
        let words = lower_block(&tb).unwrap();
        assert!(words.contains(&0x1E21_2800)); // FADD S0,S0,S1
    }

    #[test]
    fn fp16_arithmetic_words_are_emitted_without_interpreter_lowering() {
        for word in [
            0x4E41_1402u32, 0x4EC0_1422, 0x6E41_1C02, 0x6E40_3C22,
            0x4E42_1420, 0x4EC5_1483, 0x6E48_1CE6, 0x6E4B_3D49,
        ] {
            let insn = decode_a64(0xB000, word).unwrap();
            assert!(matches!(insn.op, Operation::AdvSimd { kind: 0, .. }));
            let emitted = lower_block(&TranslationBlock { guest_start: 0xB000, instructions: vec![insn], direct_link_target: None }).unwrap();
            assert!(emitted.contains(&word), "FP16 host instruction {word:#010x} must be emitted directly");
        }
    }
}
