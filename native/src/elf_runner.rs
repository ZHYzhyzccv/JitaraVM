//! 最小 ELF64 AArch64 装载与阶段 1 运行验证器。
//! 仅接受静态 ET_EXEC/EM_AARCH64，加载 PT_LOAD；不实现 Linux ABI、动态链接器或 syscall。

use crate::code_cache;
use crate::translator::{execute_tb, translate_block, CpuState, ExecuteError, GuestMemory, MemoryError, Pl011, TranslationBlock};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Instant;
use std::sync::Arc;

const ELF_HEADER_SIZE: usize = 64;
const ELF_PROGRAM_HEADER_SIZE: usize = 56;
const MAX_GUEST_RAM: usize = 256 * 1024 * 1024;
const STACK_RESERVE: usize = 2 * 1024 * 1024;
const TB_CACHE_CAPACITY: usize = 128;

#[derive(Debug)]
pub enum ElfRunError {
    InvalidElf(&'static str),
    InvalidSegment(&'static str),
    Memory(MemoryError),
    Decode(String),
    Execute(ExecuteError),
    NativeJit(String),
}

impl std::fmt::Display for ElfRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidElf(message) => write!(f, "invalid AArch64 ELF: {message}"),
            Self::InvalidSegment(message) => write!(f, "invalid ELF PT_LOAD: {message}"),
            Self::Memory(error) => write!(f, "{error}"),
            Self::Decode(error) => write!(f, "{error}"),
            Self::Execute(error) => write!(f, "{error}"),
            Self::NativeJit(error) => write!(f, "native A64 code cache error: {error}"),
        }
    }
}

impl std::error::Error for ElfRunError {}

#[derive(Debug)]
pub struct ElfRunReport {
    pub serial_output: Vec<u8>,
    pub instruction_count: u64,
    pub translated_blocks: usize,
    pub block_cache_hits: u64,
    pub direct_link_hits: u64,
    /// BLR/BR/RET 动态 dispatch table 命中次数。
    pub indirect_link_hits: u64,
    /// 被 SMC 页失效移除的 TB 数量。
    pub smc_invalidations: u64,
    /// 收到写入通知的不同 4 KiB guest code page 数量。
    pub smc_pages_invalidated: u64,
    pub native_blocks_executed: u64,
    pub interpreter_blocks_executed: u64,
    pub stopped_by_guest: bool,
    pub backend: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct LoadSegment {
    offset: u64,
    vaddr: u64,
    file_size: u64,
    memory_size: u64,
    alignment: u64,
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, ElfRunError> {
    let bytes = data.get(offset..offset + 2).ok_or(ElfRunError::InvalidElf("truncated u16"))?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}
fn read_u32(data: &[u8], offset: usize) -> Result<u32, ElfRunError> {
    let bytes = data.get(offset..offset + 4).ok_or(ElfRunError::InvalidElf("truncated u32"))?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}
fn read_u64(data: &[u8], offset: usize) -> Result<u64, ElfRunError> {
    let bytes = data.get(offset..offset + 8).ok_or(ElfRunError::InvalidElf("truncated u64"))?;
    Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
}

fn align_down(value: u64, alignment: u64) -> u64 { value & !(alignment - 1) }
fn align_up(value: u64, alignment: u64) -> Option<u64> { value.checked_add(alignment - 1).map(|v| v & !(alignment - 1)) }

fn parse_segments(elf: &[u8]) -> Result<(u64, Vec<LoadSegment>), ElfRunError> {
    if elf.len() < ELF_HEADER_SIZE { return Err(ElfRunError::InvalidElf("header shorter than 64 bytes")); }
    if &elf[0..4] != b"\x7FELF" { return Err(ElfRunError::InvalidElf("ELF magic missing")); }
    if elf[4] != 2 { return Err(ElfRunError::InvalidElf("only ELF64 is accepted")); }
    if elf[5] != 1 { return Err(ElfRunError::InvalidElf("only little-endian ELF is accepted")); }
    if elf[6] != 1 { return Err(ElfRunError::InvalidElf("unsupported ELF version")); }
    if read_u16(elf, 16)? != 2 { return Err(ElfRunError::InvalidElf("only static ET_EXEC is supported")); }
    if read_u16(elf, 18)? != 183 { return Err(ElfRunError::InvalidElf("e_machine is not EM_AARCH64 (183)")); }
    let entry = read_u64(elf, 24)?;
    let program_offset = usize::try_from(read_u64(elf, 32)?).map_err(|_| ElfRunError::InvalidElf("program header offset overflow"))?;
    let header_size = read_u16(elf, 52)? as usize;
    let program_entry_size = read_u16(elf, 54)? as usize;
    let program_count = read_u16(elf, 56)? as usize;
    if header_size < ELF_HEADER_SIZE { return Err(ElfRunError::InvalidElf("invalid ELF header size")); }
    if program_entry_size < ELF_PROGRAM_HEADER_SIZE { return Err(ElfRunError::InvalidElf("program header entry smaller than ELF64 standard")); }
    let table_size = program_entry_size.checked_mul(program_count).ok_or(ElfRunError::InvalidElf("program header table overflow"))?;
    if program_offset.checked_add(table_size).filter(|end| *end <= elf.len()).is_none() {
        return Err(ElfRunError::InvalidElf("program header table outside file"));
    }

    let mut segments = Vec::new();
    for index in 0..program_count {
        let offset = program_offset + index * program_entry_size;
        if read_u32(elf, offset)? != 1 { continue; } // PT_LOAD
        let p_offset = read_u64(elf, offset + 8)?;
        let p_vaddr = read_u64(elf, offset + 16)?;
        let p_filesz = read_u64(elf, offset + 32)?;
        let p_memsz = read_u64(elf, offset + 40)?;
        let p_align = read_u64(elf, offset + 48)?;
        if p_filesz > p_memsz { return Err(ElfRunError::InvalidSegment("p_filesz exceeds p_memsz")); }
        if p_vaddr.checked_add(p_memsz).is_none() { return Err(ElfRunError::InvalidSegment("guest virtual address overflow")); }
        let file_start = usize::try_from(p_offset).map_err(|_| ElfRunError::InvalidSegment("file offset overflow"))?;
        let file_len = usize::try_from(p_filesz).map_err(|_| ElfRunError::InvalidSegment("file size overflow"))?;
        if file_start.checked_add(file_len).filter(|end| *end <= elf.len()).is_none() {
            return Err(ElfRunError::InvalidSegment("segment extends beyond ELF file"));
        }
        if p_align > 1 && !p_align.is_power_of_two() { return Err(ElfRunError::InvalidSegment("p_align is not a power of two")); }
        segments.push(LoadSegment { offset: p_offset, vaddr: p_vaddr, file_size: p_filesz, memory_size: p_memsz, alignment: p_align.max(1) });
    }
    if segments.is_empty() { return Err(ElfRunError::InvalidElf("no PT_LOAD segments")); }
    if !segments.iter().any(|segment| entry >= segment.vaddr && entry < segment.vaddr.saturating_add(segment.memory_size)) {
        return Err(ElfRunError::InvalidElf("entry point is not inside a PT_LOAD segment"));
    }
    Ok((entry, segments))
}

fn load_elf(elf: &[u8]) -> Result<(CpuState, GuestMemory), ElfRunError> {
    let (entry, segments) = parse_segments(elf)?;
    let minimum = segments.iter().map(|s| align_down(s.vaddr, 0x1000)).min().unwrap();
    let mut maximum = 0u64;
    for segment in &segments {
        let segment_end = segment.vaddr.checked_add(segment.memory_size)
            .ok_or(ElfRunError::InvalidSegment("guest address overflow while sizing RAM"))?;
        let rounded_end = align_up(segment_end, 0x1000)
            .ok_or(ElfRunError::InvalidSegment("guest address alignment overflow"))?;
        maximum = maximum.max(rounded_end);
    }
    let image_span = usize::try_from(maximum.checked_sub(minimum).ok_or(ElfRunError::InvalidElf("segment address range underflow"))?)
        .map_err(|_| ElfRunError::InvalidElf("guest image span overflow"))?;
    let total_size = image_span.checked_add(STACK_RESERVE).ok_or(ElfRunError::InvalidElf("guest RAM size overflow"))?;
    if total_size > MAX_GUEST_RAM { return Err(ElfRunError::InvalidElf("ELF image exceeds 256 MiB stage-1 loader limit")); }

    let mut memory = GuestMemory::new(minimum, total_size);
    for segment in &segments {
        let start = usize::try_from(segment.offset).map_err(|_| ElfRunError::InvalidSegment("segment offset overflow"))?;
        let length = usize::try_from(segment.file_size).map_err(|_| ElfRunError::InvalidSegment("segment length overflow"))?;
        let destination = memory.load_bytes_mut(segment.vaddr, length).map_err(ElfRunError::Memory)?;
        destination.copy_from_slice(&elf[start..start + length]);
        // GuestMemory 初始化为 0，p_memsz - p_filesz 部分自然是 BSS。
        let _ = segment.alignment;
    }

    let mut cpu = CpuState::default();
    cpu.pc = entry;
    cpu.sp = (minimum + total_size as u64 - 16) & !0xF;
    Ok((cpu, memory))
}

/// 执行静态 AArch64 ELF。ARM64 主机对可降低的 TB 执行生成的宿主 A64 代码；
/// 不支持的 TB 回退 IR 解释器。非 ARM64 开发主机仅运行解释器语义。
pub fn run_aarch64_elf(elf: &[u8], max_instructions: u64) -> Result<ElfRunReport, ElfRunError> {
    let (mut cpu, mut memory) = load_elf(elf)?;
    let mut uart = Pl011::default();
    let mut translated: HashMap<u64, Arc<TranslationBlock>> = HashMap::new();
    let mut lru: VecDeque<u64> = VecDeque::new();
    let mut cache_hits = 0u64;
    let mut direct_link_hits = 0u64;
    let mut tb_pages: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut smc_invalidations = 0u64;
    let mut smc_pages_invalidated = 0u64;
    let mut total_translated_blocks = 0usize;
    let mut native_blocks_executed = 0u64;
    let mut interpreter_blocks_executed = 0u64;

    #[cfg(target_arch = "aarch64")]
    let mut native_cache: HashMap<u64, code_cache::CompiledBlock> = HashMap::new();
    #[cfg(target_arch = "aarch64")]
    let mut native_fallback: HashSet<u64> = HashSet::new();
    #[cfg(target_arch = "aarch64")]
    let mut native_dispatch = code_cache::NativeDispatchTable::new(4096);
    #[cfg(target_arch = "aarch64")]
    { cpu.native_dispatch_table = native_dispatch.as_ptr() as u64; }
    #[cfg(target_arch = "aarch64")]
    let backend = "ARM64 native A64 TB lowering + Q-register AdvSIMD + LDAR/release TB chaining + 4 KiB software SMC";
    #[cfg(not(target_arch = "aarch64"))]
    let backend = "host IR interpreter (AArch64 native code cannot run on this host)";

    cpu.instruction_budget = max_instructions;
    while !cpu.halted && cpu.instruction_count < max_instructions {
        let pc = cpu.pc;

        let block = if let Some(existing) = translated.get(&pc) {
            cache_hits += 1;
            lru.retain(|cached_pc| *cached_pc != pc);
            lru.push_back(pc); // 命中时移动到队尾，形成真正的 LRU 顺序
            Arc::clone(existing)
        } else {
            let block = translate_block(pc, 64, |address| memory.load_u32(address))
                .map_err(|error| ElfRunError::Decode(error.to_string()))?;
            if block.instructions.is_empty() { return Err(ElfRunError::Decode(format!("empty TB at {pc:#x}"))); }
            let block = Arc::new(block);
            total_translated_blocks += 1;
            let pages: HashSet<u64> = block.instructions.iter().map(|insn| insn.pc & !0xFFF).collect();
            for page in &pages { memory.protect_code_page(*page); }
            tb_pages.insert(pc, pages.into_iter().collect());
            translated.insert(pc, Arc::clone(&block));
            lru.push_back(pc);
            if translated.len() > TB_CACHE_CAPACITY {
                if let Some(old_pc) = lru.pop_front() {
                    translated.remove(&old_pc);
                    let old_pages = tb_pages.remove(&old_pc).unwrap_or_default();
                    #[cfg(target_arch = "aarch64")]
                    {
                        for source in native_cache.values_mut() { source.unlink_target(old_pc); }
                        native_cache.remove(&old_pc);
                        native_fallback.remove(&old_pc);
                        native_dispatch.remove(old_pc);
                    }
                    // 同一代码页可能还有其他 TB；仅当最后一个 TB 离开缓存时解除软件保护。
                    for page in old_pages {
                        if !tb_pages.values().any(|pages| pages.contains(&page)) {
                            memory.unprotect_code_page(page);
                        }
                    }
                }
            }
            block
        };
        cpu.pc = pc;

        #[cfg(target_arch = "aarch64")]
        {
            if !native_cache.contains_key(&pc) && !native_fallback.contains(&pc) {
                match code_cache::CompiledBlock::compile(Arc::clone(&block)) {
                    Ok(compiled) => {
                        let entry = compiled.entry_address();
                        native_cache.insert(pc, compiled);
                        native_dispatch.insert(pc, entry);
                    }
                    Err(error) => {
                        // AdvSIMD 明确禁止在 Android ARM64 生产执行时回退解释器。
                        if block.instructions.iter().any(|insn| matches!(insn.op, crate::translator::Operation::AdvSimd { .. })) {
                            return Err(ElfRunError::NativeJit(format!("AdvSIMD native lowering required at {pc:#x}: {error}")));
                        }
                        native_fallback.insert(pc);
                    }
                }
                // 新目标编译完成时，回填所有已编译源 TB 的入边；也处理本 TB 的自环。
                if let Some(target_entry) = native_cache.get(&pc).map(|compiled| compiled.entry_address()) {
                    for source in native_cache.values_mut() { source.bind_target(pc, target_entry); }
                }
                let targets: Vec<(u64, usize)> = native_cache.iter().map(|(target_pc, target)| (*target_pc, target.entry_address())).collect();
                if let Some(source) = native_cache.get_mut(&pc) {
                    for (target_pc, target_entry) in targets { source.bind_target(target_pc, target_entry); }
                }
            }
            if let Some(compiled) = native_cache.get(&pc) {
                let status = compiled.execute(&mut cpu, &mut memory, &mut uart);
                if status == 2 { return Err(ElfRunError::InvalidElf("guest instruction budget exhausted inside native TB chain")); }
                if status != 0 { return Err(ElfRunError::Execute(ExecuteError::InvalidInstructionState { pc })); }
                native_blocks_executed += 1;
            } else {
                execute_tb(&block, &mut cpu, &mut memory, &mut uart).map_err(ElfRunError::Execute)?;
                interpreter_blocks_executed += 1;
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            execute_tb(&block, &mut cpu, &mut memory, &mut uart).map_err(ElfRunError::Execute)?;
            interpreter_blocks_executed += 1;
        }

        // 页粒度软件 SMC：只失效被写入的受保护代码页，其他翻译块继续保留。
        let invalidated_pages = memory.take_invalidated_code_pages();
        for page in invalidated_pages {
            smc_pages_invalidated += 1;
            let stale_blocks: Vec<u64> = tb_pages.iter()
                .filter_map(|(start, pages)| if pages.contains(&page) { Some(*start) } else { None })
                .collect();
            for stale_pc in stale_blocks {
                // 一个 TB 可能跨越多个被写页；同一轮多页失效只统计/释放一次。
                if translated.remove(&stale_pc).is_none() { continue; }
                lru.retain(|item| *item != stale_pc);
                let removed_pages = tb_pages.remove(&stale_pc).unwrap_or_default();
                #[cfg(target_arch = "aarch64")]
                {
                    // 先解除所有指向即将释放 TB 的机器码入边，再释放目标映射。
                    for source in native_cache.values_mut() { source.unlink_target(stale_pc); }
                    native_cache.remove(&stale_pc);
                    native_fallback.remove(&stale_pc);
                    native_dispatch.remove(stale_pc);
                }
                // 一个跨页 TB 被失效时，也要清理它独占的其他代码页保护标记。
                for removed_page in removed_pages {
                    if !tb_pages.values().any(|pages| pages.contains(&removed_page)) {
                        memory.unprotect_code_page(removed_page);
                    }
                }
                smc_invalidations += 1;
            }
            memory.unprotect_code_page(page);
        }
    }

    if !cpu.halted && cpu.instruction_count >= max_instructions {
        return Err(ElfRunError::InvalidElf("guest reached instruction limit without WFE/WFI/HLT"));
    }
    #[cfg(target_arch = "aarch64")]
    { direct_link_hits = cpu.native_chain_count.saturating_sub(cpu.native_indirect_chain_count); }
    Ok(ElfRunReport {
        serial_output: uart.output,
        instruction_count: cpu.instruction_count,
        translated_blocks: total_translated_blocks,
        block_cache_hits: cache_hits,
        direct_link_hits,
        indirect_link_hits: cpu.native_indirect_chain_count,
        smc_invalidations,
        smc_pages_invalidated,
        native_blocks_executed,
        interpreter_blocks_executed,
        stopped_by_guest: cpu.halted,
        backend,
    })
}

/// 跑 AdvSIMD 白名单自测 ELF：排列、归约、widening、DUP/INS、LD1/2/3/4 与 ST1/2/3/4。
pub fn run_neon_self_test() -> Result<ElfRunReport, ElfRunError> {
    run_aarch64_elf(include_bytes!("../../examples/neon_extended_smoke.elf"), 100_000)
}

/// 单独验证 FP16 向量 FADD/FSUB/FMUL/FDIV。宿主缺少 ASIMDHP 时拒绝执行，避免 SIGILL。
pub fn run_fp16_self_test() -> Result<ElfRunReport, ElfRunError> {
    #[cfg(target_arch = "aarch64")]
    if !code_cache::host_has_asimd_fp16() {
        return Err(ElfRunError::NativeJit("host CPU does not advertise HWCAP_ASIMDHP; FP16 ELF was not executed".into()));
    }
    #[cfg(not(target_arch = "aarch64"))]
    return Err(ElfRunError::NativeJit("FP16 native ELF requires an AArch64 host".into()));
    #[cfg(target_arch = "aarch64")]
    run_aarch64_elf(include_bytes!("../../examples/fp16_smoke.elf"), 50_000)
}

/// BL/BLR/RET 调用链测试：第一次 RET miss 返回 runner，之后通过动态表直接回链。
pub fn run_call_chain_self_test() -> Result<ElfRunReport, ElfRunError> {
    run_aarch64_elf(include_bytes!("../../examples/call_chain.elf"), 100_000)
}

/// 跑 SMC 自测 ELF：先执行并缓存旧指令，再覆盖该代码字并验证按页失效/重译。
pub fn run_smc_self_test() -> Result<ElfRunReport, ElfRunError> {
    run_aarch64_elf(include_bytes!("../../examples/smc_smoke.elf"), 50_000)
}

/// 生成固定的裸 AArch64 ELF64 测试客体。客体使用 PL011 地址 0x09000000，
/// LDRB post-index 逐字读取字符串、STRB 写 UART，最后 WFE 停机。
pub fn hello_guest_elf() -> Vec<u8> {
    let words: [u32; 7] = [
        0xD2A1_2000, // movz x0, #0x900, lsl #16 -> 0x09000000
        0x1000_00C1, // adr x1, msg (PC + 0x18)
        0x3840_1422, // ldrb w2, [x1], #1
        0x3400_0062, // cbz w2, done
        0x3900_0002, // strb w2, [x0]
        0x17FF_FFFD, // b loop
        0xD503_205F, // wfe
    ];
    let mut code = Vec::new();
    for word in words { code.extend_from_slice(&word.to_le_bytes()); }
    code.extend_from_slice(b"hello from guest\n\0");

    // 将唯一 PT_LOAD 的文件偏移对齐到 4 KiB，使 p_offset/p_vaddr 满足常见 ELF 对齐约束。
    let mut elf = vec![0u8; 0x1000];
    elf[0..16].copy_from_slice(&[0x7F, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    put_u16(&mut elf, 16, 2);       // ET_EXEC
    put_u16(&mut elf, 18, 183);     // EM_AARCH64
    put_u32(&mut elf, 20, 1);       // EV_CURRENT
    put_u64(&mut elf, 24, 0x400000); // e_entry
    put_u64(&mut elf, 32, 64);      // e_phoff
    put_u16(&mut elf, 52, 64);      // e_ehsize
    put_u16(&mut elf, 54, 56);      // e_phentsize
    put_u16(&mut elf, 56, 1);       // e_phnum
    put_u32(&mut elf, 64, 1);       // PT_LOAD
    put_u32(&mut elf, 68, 5);       // PF_R | PF_X
    put_u64(&mut elf, 72, 0x1000);  // p_offset
    put_u64(&mut elf, 80, 0x400000); // p_vaddr
    put_u64(&mut elf, 88, 0x400000); // p_paddr
    put_u64(&mut elf, 96, code.len() as u64); // p_filesz
    put_u64(&mut elf, 104, code.len() as u64); // p_memsz
    put_u64(&mut elf, 112, 0x1000); // p_align
    elf.extend_from_slice(&code);
    elf
}

/// 同一循环 TB 对照解释器、native TB 每轮回到 runner、native 自链接三种路径。
/// ARM64 上 linked 模式将 B.NE 的 link-cell 指向自身，循环内部不返回 Rust 调度器。
pub fn run_jit_benchmark(iterations: u64) -> Result<String, String> {
    let count = iterations.clamp(1, 2_000_000);
    let words = [0x9100_0400u32, 0xF100_0421, 0x54FF_FFC1];
    let instructions = words.iter().enumerate()
        .map(|(i, word)| crate::translator::decode_a64(0x1000 + (i as u64) * 4, *word).map_err(|error| error.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let block = Arc::new(TranslationBlock { guest_start: 0x1000, instructions, direct_link_target: Some(0x1000) });

    let mut interpreted_cpu = CpuState::default(); interpreted_cpu.pc = 0x1000; interpreted_cpu.x[1] = count;
    let mut interpreted_memory = GuestMemory::new(0, 0x1000);
    let mut interpreted_uart = Pl011::default();
    let interpreter_start = Instant::now();
    while interpreted_cpu.x[1] != 0 {
        execute_tb(&block, &mut interpreted_cpu, &mut interpreted_memory, &mut interpreted_uart)
            .map_err(|error| format!("IR interpreter error: {error}"))?;
    }
    let interpreter_elapsed = interpreter_start.elapsed();
    if interpreted_cpu.x[0] != count { return Err("interpreter benchmark result mismatch".into()); }

    #[cfg(target_arch = "aarch64")]
    {
        let compiled = code_cache::CompiledBlock::compile(Arc::clone(&block))
            .map_err(|error| format!("native lowering compile failed: {error}"))?;
        let mut unlinked_cpu = CpuState::default(); unlinked_cpu.pc = 0x1000; unlinked_cpu.x[1] = count;
        let mut unlinked_memory = GuestMemory::new(0, 0x1000);
        let mut unlinked_uart = Pl011::default();
        let unlinked_start = Instant::now();
        while unlinked_cpu.x[1] != 0 {
            let status = compiled.execute(&mut unlinked_cpu, &mut unlinked_memory, &mut unlinked_uart);
            if status != 0 { return Err(format!("unlinked native TB returned status {status}")); }
        }
        let unlinked_elapsed = unlinked_start.elapsed();
        if unlinked_cpu.x[0] != count { return Err("unlinked native benchmark result mismatch".into()); }

        let mut linked = code_cache::CompiledBlock::compile(Arc::clone(&block))
            .map_err(|error| format!("native chained lowering compile failed: {error}"))?;
        let linked_entry = linked.entry_address();
        linked.bind_target(0x1000, linked_entry); // 将 B.NE 的 cell 指向自身，形成机器码内循环
        let mut linked_cpu = CpuState::default(); linked_cpu.pc = 0x1000; linked_cpu.x[1] = count;
        let mut linked_memory = GuestMemory::new(0, 0x1000);
        let mut linked_uart = Pl011::default();
        let linked_start = Instant::now();
        let status = linked.execute(&mut linked_cpu, &mut linked_memory, &mut linked_uart);
        let linked_elapsed = linked_start.elapsed();
        if status != 0 { return Err(format!("linked native TB returned status {status}")); }
        if linked_cpu.x[0] != count { return Err("linked native benchmark result mismatch".into()); }
        if linked_cpu.native_chain_count != count.saturating_sub(1) { return Err(format!("native self-chain count mismatch: {}", linked_cpu.native_chain_count)); }
        let interpreter_ratio = interpreter_elapsed.as_secs_f64() / linked_elapsed.as_secs_f64().max(1e-9);
        let chaining_ratio = unlinked_elapsed.as_secs_f64() / linked_elapsed.as_secs_f64().max(1e-9);
        Ok(format!(
            "JIT 性能自测 PASS\n循环次数：{count}；三个后端结果均为 x0={count}\nIR interpreter：{:.3} ms\nNative TB（每轮返回 runner）：{:.3} ms\nNative TB（机器码自链接）：{:.3} ms\nTB chaining：{} 次 native 直链\n解释器/链化耗时比：{:.2}x；未链化/链化耗时比：{:.2}x\n说明：设备实测数值仅对当前手机有效，不代表 Windows 工作负载。",
            interpreter_elapsed.as_secs_f64() * 1000.0, unlinked_elapsed.as_secs_f64() * 1000.0,
            linked_elapsed.as_secs_f64() * 1000.0, linked_cpu.native_chain_count, interpreter_ratio, chaining_ratio
        ))
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        Ok(format!(
            "解释执行自测 PASS：循环次数 {count}，x0={}。宿主架构 {} 无法执行生成的 AArch64 机器码（native TB），未报告链化跑分。解释器耗时 {:.3} ms。",
            interpreted_cpu.x[0], std::env::consts::ARCH, interpreter_elapsed.as_secs_f64() * 1000.0
        ))
    }
}

fn put_u16(data: &mut [u8], offset: usize, value: u16) { data[offset..offset + 2].copy_from_slice(&value.to_le_bytes()); }
fn put_u32(data: &mut [u8], offset: usize, value: u32) { data[offset..offset + 4].copy_from_slice(&value.to_le_bytes()); }
fn put_u64(data: &mut [u8], offset: usize, value: u64) { data[offset..offset + 8].copy_from_slice(&value.to_le_bytes()); }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_elf_prints_expected_uart_text() {
        let report = run_aarch64_elf(&hello_guest_elf(), 10_000).unwrap();
        assert_eq!(report.serial_output, b"hello from guest\n");
        assert!(report.stopped_by_guest);
        assert!(report.instruction_count > 0);
    }

    #[test]
    fn clang_generated_external_elf_prints_expected_uart_text() {
        let elf = include_bytes!("../../examples/hello_uart.elf");
        let report = run_aarch64_elf(elf, 10_000).unwrap();
        assert_eq!(report.serial_output, b"hello from guest\n");
        assert!(report.stopped_by_guest);
    }

    #[test]
    fn fp_smoke_elf_runs_scalar_fp_and_uart() {
        let elf = include_bytes!("../../examples/fp_smoke.elf");
        let report = run_aarch64_elf(elf, 10_000).unwrap();
        assert_eq!(report.serial_output, b"F");
        assert!(report.stopped_by_guest);
        assert!(report.instruction_count >= 8);
    }

    #[test]
    fn exclusive_smoke_elf_completes_store_exclusive() {
        let elf = include_bytes!("../../examples/exclusive_smoke.elf");
        let report = run_aarch64_elf(elf, 10_000).unwrap();
        assert_eq!(report.serial_output, b"A");
        assert!(report.stopped_by_guest);
    }

    #[test]
    fn lse_atomic_smoke_elf_executes_ldadd_cas_and_swp() {
        let elf = include_bytes!("../../examples/atomic_smoke.elf");
        let report = run_aarch64_elf(elf, 10_000).unwrap();
        assert_eq!(report.serial_output, b"L");
        assert!(report.stopped_by_guest);
    }

    #[test]
    #[cfg(target_arch = "aarch64")]
    fn neon_smoke_elf_verifies_vector_integer_and_fp_results() {
        let report = run_neon_self_test().unwrap();
        assert_eq!(report.serial_output, b"E");
        assert!(report.stopped_by_guest);
        assert!(report.instruction_count > 50);
        assert!(report.native_blocks_executed > 0);
        assert_eq!(report.interpreter_blocks_executed, 0, "AArch64 AdvSIMD test must not fall back to the interpreter");
    }

    #[test]
    fn neon_extended_elf_contains_every_advertised_instruction_family() {
        let elf = include_bytes!("../../examples/neon_extended_smoke.elf");
        let (entry, segments) = parse_segments(elf).unwrap();
        assert_eq!(entry, 0x400000);
        let text = segments.iter().find(|segment| segment.flags & 1 != 0).expect("executable PT_LOAD");
        let words: Vec<u32> = text.bytes.chunks_exact(4).map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap())).collect();
        for expected in [
            0x4E01_0CA0u32, // DUP GPR -> V
            0x4E07_1CA0,   // INS GPR -> lane
            0x6E02_4023,   // EXT
            0x4E20_1823, 0x6E20_0823, 0x4E20_0823, // REV16/32/64
            0x4E82_2823, 0x4E82_6823, // TRN1/TRN2
            0x4E82_3823, 0x4E82_7823, // ZIP1/ZIP2
            0x4E82_1823, 0x4E82_5823, // UZP1/UZP2
            0x4E31_B885, // ADDV
            0x4E30_A885, 0x4E31_A885, 0x6E30_A885, 0x6E31_A885, // signed/unsigned MAXV/MINV
            0x0E27_C0C8, 0x2E27_C0C8, // SMULL/UMULL
            0x4C40_A021, // LD1 2 registers
            0x4C40_7024, // LD1 1 register
            0x4C40_802A, 0x4C40_402E, 0x4C40_0034, // LD2/LD3/LD4
            0x4C00_7049, 0x4C00_A054, 0x4C00_6054, 0x4C00_2054, // ST1 1/2/3/4-register
            0x4C00_804A, 0x4C00_404E, 0x4C00_0054, // ST2/ST3/ST4
        ] {
            assert!(words.contains(&expected), "ELF sample missing encoded instruction {expected:#010x}");
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn fp16_elf_executes_native_and_checks_arithmetic_results() {
        let report = run_fp16_self_test().unwrap();
        assert_eq!(report.serial_output, b"H");
        assert!(report.stopped_by_guest);
        assert!(report.native_blocks_executed > 0);
        assert_eq!(report.interpreter_blocks_executed, 0);
    }

    #[test]
    fn call_chain_elf_checks_direct_bl_indirect_blr_and_ret() {
        let report = run_call_chain_self_test().unwrap();
        assert_eq!(report.serial_output, b"C");
        assert!(report.stopped_by_guest);
        #[cfg(target_arch = "aarch64")]
        {
            assert!(report.native_blocks_executed > 0);
            assert_eq!(report.interpreter_blocks_executed, 0);
            assert!(report.indirect_link_hits > 0, "BLR/RET should hit the native dispatch table after warmup");
            assert!(report.direct_link_hits > 0, "direct BL should use static LinkCell chaining");
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn fp16_elf_runs_on_native_host_and_checks_all_four_basic_ops() {
        let report = run_fp16_self_test().unwrap();
        assert_eq!(report.serial_output, b"H");
        assert!(report.stopped_by_guest);
        assert!(report.native_blocks_executed > 0);
        assert_eq!(report.interpreter_blocks_executed, 0);
    }

    #[test]
    fn smc_smoke_elf_retranslates_modified_code_page() {
        let report = run_smc_self_test().unwrap();
        assert_eq!(report.serial_output, b"S");
        assert!(report.stopped_by_guest);
        assert!(report.smc_pages_invalidated >= 1, "expected one protected 4 KiB code page to be invalidated");
        assert!(report.smc_invalidations >= 2, "expected cached blocks on modified code page to be invalidated");
        assert!(report.translated_blocks >= 5, "expected translation before and after SMC");
        #[cfg(target_arch = "aarch64")]
        {
            assert!(report.native_blocks_executed > 0);
            assert_eq!(report.interpreter_blocks_executed, 0, "SMC test should stay on native TBs on ARM64");
        }
    }

    #[test]
    fn clang_generated_loop_bench_runs_expected_instruction_count() {
        let elf = include_bytes!("../../examples/loop_bench.elf");
        let report = run_aarch64_elf(elf, 10_000).unwrap();
        assert!(report.stopped_by_guest);
        assert_eq!(report.instruction_count, 3_002);
    }

    #[test]
    fn loop_benchmark_checks_matching_results() {
        let result = run_jit_benchmark(1_000).unwrap();
        assert!(result.contains("x0=1000"));
        #[cfg(not(target_arch = "aarch64"))]
        assert!(result.contains("无法执行生成的 AArch64 机器码"));
    }

    #[test]
    fn rejects_non_aarch64_elf() {
        let mut elf = hello_guest_elf();
        put_u16(&mut elf, 18, 62);
        assert!(matches!(run_aarch64_elf(&elf, 100), Err(ElfRunError::InvalidElf(_))));
    }
}

#[cfg(test)]
mod extended_guest_tests {
    use super::*;

    #[test]
    fn extended_neon_elf_is_static_aarch64_and_contains_high_frequency_ops() {
        let elf = include_bytes!("../../examples/neon_extended_smoke.elf");
        let (entry, segments) = parse_segments(elf).unwrap();
        assert_eq!(entry, 0x400000);
        let text = segments.iter().find(|segment| segment.flags & 1 != 0).expect("executable PT_LOAD");
        let words: Vec<u32> = text.bytes.chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap())).collect();
        for expected in [
            0x4E01_0CA0u32, // DUP GPR -> V
            0x4E07_1CA0,   // INS GPR -> lane
            0x4E14_0423,   // DUP lane -> vector
            0x6E09_4420,   // INS vector lane -> vector lane
            0x6E02_4023,   // EXT
            0x4E20_1823, 0x6E20_0823, 0x4E20_0823, // REV16/32/64
            0x4E82_2823, 0x4E82_6823, // TRN1/TRN2
            0x4E82_3823, 0x4E82_7823, // ZIP1/ZIP2
            0x4E82_1823, 0x4E82_5823, // UZP1/UZP2
            0x4E31_B885, // ADDV
            0x4E30_A885, 0x4E31_A885, 0x6E30_A885, 0x6E31_A885, // MAXV/MINV signed + unsigned
            0x0E27_C0C8, 0x2E27_C0C8, // SMULL/UMULL
            0x4C40_A021, // LD1 2 registers
            0x4C40_7024, // LD1 1 register
            0x4C40_603C, 0x4C40_203C, // LD1 3/4 registers
            0x4C40_802A, 0x4C40_402E, 0x4C40_0034, // LD2/LD3/LD4
            0x4C00_7049, 0x4C00_A054, 0x4C00_6054, 0x4C00_2054, // ST1 1/2/3/4-register
            0x4C00_804A, 0x4C00_404E, 0x4C00_0054, // ST2/ST3/ST4
        ] {
            assert!(words.contains(&expected), "ELF sample missing encoded instruction {expected:#010x}");
        }
    }

    #[test]
    fn call_chain_elf_is_static_aarch64_and_has_bl_blr_ret() {
        let elf = include_bytes!("../../examples/call_chain.elf");
        let (entry, segments) = parse_segments(elf).unwrap();
        assert_eq!(entry, 0x400000);
        assert!(!segments.is_empty());
        let text = segments.iter().find(|segment| segment.flags & 1 != 0).unwrap();
        let words: Vec<u32> = text.bytes.chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap())).collect();
        assert!(words.iter().any(|word| word & 0xFC00_0000 == 0x9400_0000), "sample must contain BL");
        let blr_count = words.iter().filter(|word| **word & 0xFFFF_FC1F == 0xD63F_0000).count();
        assert!(blr_count >= 3, "sample must contain a warm BLR target plus a cold-miss/warm-hit pair, found {blr_count}");
        assert!(words.iter().any(|word| word & 0xFFFF_FC1F == 0xD65F_0000), "sample must contain RET");
    }

    #[test]
    fn fp16_elf_is_static_aarch64_and_contains_fp16_ops() {
        let elf = include_bytes!("../../examples/fp16_smoke.elf");
        let (entry, segments) = parse_segments(elf).unwrap();
        assert_eq!(entry, 0x400000);
        let text = segments.iter().find(|segment| segment.flags & 1 != 0).unwrap();
        let words: Vec<u32> = text.bytes.chunks_exact(4)
            .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap())).collect();
        for expected in [0x4E41_1402u32, 0x4EC0_1422, 0x6E41_1C02, 0x6E40_3C22] {
            assert!(words.contains(&expected), "FP16 ELF missing instruction {expected:#010x}");
        }
    }
}
