//! ARM64 native TB code cache。
//!
//! 与旧版 Rust dispatcher trampoline 不同，本模块把 TranslationBlock 交给
//! native_lowering::lower_block，生成一段可直接执行的宿主 AArch64 指令流。
//! ALU、标量/向量 FP、AdvSIMD 整数/排列/比较/移位和分支由机器码完成；
//! guest bus 访存、系统寄存器模型和单 vCPU exclusive/LSE monitor 使用窄粒度 helper。
//! AdvSIMD TB 若 lowering 失败会由上层拒绝，不允许回退解释器。

#[cfg(target_arch = "aarch64")]
mod arm64 {
    use crate::native_lowering::lower_block_with_links;
    use crate::translator::{CpuState, GuestMemory, Pl011, TranslationBlock};
    use std::{io, ptr, sync::{Arc, atomic::{AtomicU64, AtomicUsize, Ordering}}};

    type NativeEntry = unsafe extern "C" fn(*mut CpuState, *mut GuestMemory, *mut Pl011) -> i32;

    /// 按 CTR_EL0 提供的 cache line 大小维护刚写入的机器码。
    /// DC/IC 用户态权限受 SCTLR_EL1.UCI 和 OEM 内核策略影响，仍需设备验证。
    unsafe fn flush_instruction_cache(start: *mut u8, length: usize) {
        use core::arch::asm;
        let ctr: u64;
        asm!("mrs {value}, ctr_el0", value = out(reg) ctr, options(nomem, nostack, preserves_flags));
        let d_line = 4usize << (((ctr >> 16) & 0xF) as usize);
        let i_line = 4usize << ((ctr & 0xF) as usize);
        let begin = start as usize;
        let end = begin.saturating_add(length);

        let mut line = begin & !(d_line - 1);
        while line < end {
            asm!("dc cvau, {address}", address = in(reg) line, options(nostack));
            line = line.saturating_add(d_line);
        }
        asm!("dsb ish", options(nostack, preserves_flags));

        let mut line = begin & !(i_line - 1);
        while line < end {
            asm!("ic ivau, {address}", address = in(reg) line, options(nostack));
            line = line.saturating_add(i_line);
        }
        asm!("dsb ish", options(nostack, preserves_flags));
        asm!("isb", options(nostack, preserves_flags));
    }

    /// BLR/BR/RET 使用的动态 guest-PC 到 native-entry direct-mapped 表。
    /// 单 guest vCPU 运行；原子发布保证编译完成后入口可见，当前不承诺多 vCPU 并发回收。
    #[repr(C, align(16))]
    pub struct DispatchSlot {
        guest_pc: AtomicU64,
        native_entry: AtomicUsize,
    }

    pub struct NativeDispatchTable {
        slots: Box<[DispatchSlot]>,
        mask: usize,
    }

    impl NativeDispatchTable {
        pub fn new(capacity: usize) -> Self {
            let capacity = capacity.max(2).next_power_of_two();
            let slots = (0..capacity).map(|_| DispatchSlot {
                guest_pc: AtomicU64::new(0), native_entry: AtomicUsize::new(0),
            }).collect::<Vec<_>>().into_boxed_slice();
            Self { slots, mask: capacity - 1 }
        }

        pub fn as_ptr(&self) -> *const DispatchSlot { self.slots.as_ptr() }
        pub fn mask(&self) -> usize { self.mask }

        fn index(&self, guest_pc: u64) -> usize { ((guest_pc >> 2) as usize) & self.mask }

        pub fn insert(&mut self, guest_pc: u64, native_entry: usize) {
            let slot = &self.slots[self.index(guest_pc)];
            slot.guest_pc.store(0, Ordering::Release);
            slot.native_entry.store(native_entry, Ordering::Relaxed);
            slot.guest_pc.store(guest_pc, Ordering::Release);
        }

        pub fn remove(&mut self, guest_pc: u64) {
            let slot = &self.slots[self.index(guest_pc)];
            if slot.guest_pc.load(Ordering::Acquire) == guest_pc {
                slot.guest_pc.store(0, Ordering::Release);
                slot.native_entry.store(0, Ordering::Release);
            }
        }

        pub fn lookup(&self, guest_pc: u64) -> Option<usize> {
            let slot = &self.slots[self.index(guest_pc)];
            if slot.guest_pc.load(Ordering::Acquire) != guest_pc { return None; }
            let entry = slot.native_entry.load(Ordering::Acquire);
            (entry != 0).then_some(entry)
        }
    }

    /// Android/Linux AArch64 HWCAP_ASIMDHP，FP16 指令发射前必须检查。
    pub fn host_has_asimd_fp16() -> bool {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        unsafe { (libc::getauxval(libc::AT_HWCAP) & (1 << 10)) != 0 }
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        { false }
    }

    struct LinkSlot {
        target_pc: u64,
        cell: Box<AtomicUsize>,
    }

    pub struct CompiledBlock {
        mapping: *mut libc::c_void,
        mapping_len: usize,
        entry: NativeEntry,
        _block: Arc<TranslationBlock>,
        code_bytes: usize,
        link_slots: Vec<LinkSlot>,
    }

    impl CompiledBlock {
        pub fn compile(block: Arc<TranslationBlock>) -> io::Result<Self> {
            if block.instructions.iter().any(|insn| matches!(insn.op, crate::translator::Operation::AdvSimd { word, .. } if crate::translator::is_advsimd_fp16(word)))
                && !host_has_asimd_fp16() {
                return Err(io::Error::new(io::ErrorKind::Unsupported,
                    "guest FP16 AdvSIMD requires host HWCAP_ASIMDHP"));
            }
            let lowered = lower_block_with_links(&block)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
            let mut words = lowered.words;
            let mut link_slots = Vec::with_capacity(lowered.links.len());
            for patch in &lowered.links {
                link_slots.push(LinkSlot { target_pc: patch.target_pc, cell: Box::new(AtomicUsize::new(0)) });
            }
            // 把每个 LDR literal 的数据槽回填为 LinkCell 的稳定地址。目标入口地址
            // 在目标 TB 编译完成前保持 0；之后通过 atomic store 完成 link/unlink。
            for (patch, slot) in lowered.links.iter().zip(link_slots.iter()) {
                let cell_address = (&*slot.cell as *const AtomicUsize) as usize as u64;
                let index = patch.literal_word_index;
                if index + 1 >= words.len() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "link literal outside lowered code"));
                }
                words[index] = cell_address as u32;
                words[index + 1] = (cell_address >> 32) as u32;
            }
            let code_bytes = words.len().checked_mul(4)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "native TB size overflow"))?;
            if code_bytes == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty native TB"));
            }

            // 使用宿主页大小进行 mmap；支持 4 KiB/16 KiB/64 KiB host page。
            let system_page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if system_page <= 0 { return Err(io::Error::last_os_error()); }
            let page_size = system_page as usize;
            let mapping_len = code_bytes.checked_add(page_size - 1)
                .map(|n| (n / page_size) * page_size)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "native mapping size overflow"))?;

            let mapping = unsafe {
                libc::mmap(ptr::null_mut(), mapping_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
            };
            if mapping == libc::MAP_FAILED { return Err(io::Error::last_os_error()); }

            unsafe {
                ptr::copy_nonoverlapping(words.as_ptr(), mapping as *mut u32, words.len());
                flush_instruction_cache(mapping as *mut u8, code_bytes);
                // W^X：写入期间 RW，执行期间 RX，不同时授予写与执行权限。
                if libc::mprotect(mapping, mapping_len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                    let error = io::Error::last_os_error();
                    libc::munmap(mapping, mapping_len);
                    return Err(error);
                }
            }

            let entry: NativeEntry = unsafe { std::mem::transmute(mapping) };
            Ok(Self { mapping, mapping_len, entry, _block: block, code_bytes, link_slots })
        }

        /// 进入刚才生成的宿主 A64 指令流，不调用整块 IR dispatcher。
        pub fn execute(&self, cpu: &mut CpuState, memory: &mut GuestMemory, uart: &mut Pl011) -> i32 {
            unsafe { (self.entry)(cpu, memory, uart) }
        }

        pub fn code_bytes(&self) -> usize { self.code_bytes }
        pub fn entry_address(&self) -> usize { self.mapping as usize }

        /// 为所有命中该 guest PC 的静态边回填目标 native TB 入口。
        pub fn bind_target(&mut self, target_pc: u64, target_entry: usize) {
            for slot in &self.link_slots {
                if slot.target_pc == target_pc { slot.cell.store(target_entry, Ordering::Release); }
            }
        }

        /// 目标 TB 被 SMC 失效/缓存淘汰时将入边清空；源 TB 下次执行回到 runner 慢路径。
        pub fn unlink_target(&mut self, target_pc: u64) {
            for slot in &self.link_slots {
                if slot.target_pc == target_pc { slot.cell.store(0, Ordering::Release); }
            }
        }

        /// 只用于诊断/单元测试：以 acquire 读取目标入口；执行代码仍由生成的 LDAR 读取。
        pub fn linked_entry(&self, target_pc: u64) -> Option<usize> {
            self.link_slots.iter().find(|slot| slot.target_pc == target_pc)
                .map(|slot| slot.cell.load(Ordering::Acquire))
        }

        pub fn link_targets(&self) -> impl Iterator<Item = u64> + '_ {
            self.link_slots.iter().map(|slot| slot.target_pc)
        }
    }

    impl Drop for CompiledBlock {
        fn drop(&mut self) {
            unsafe { libc::munmap(self.mapping, self.mapping_len); }
        }
    }

    #[cfg(test)]
    mod dispatch_tests {
        use super::NativeDispatchTable;

        #[test]
        fn dispatch_table_release_insert_lookup_and_remove() {
            let mut table = NativeDispatchTable::new(16);
            table.insert(0x4000, 0x1234);
            assert_eq!(table.lookup(0x4000), Some(0x1234));
            assert_eq!(table.lookup(0x4004), None);
            table.remove(0x4000);
            assert_eq!(table.lookup(0x4000), None);
        }

        #[test]
        fn dispatch_table_collision_replaces_old_pc_without_false_hit() {
            let mut table = NativeDispatchTable::new(2);
            table.insert(0x1000, 0x1111);
            table.insert(0x1010, 0x2222); // same direct-mapped slot with a 2-entry table
            assert_eq!(table.lookup(0x1000), None);
            assert_eq!(table.lookup(0x1010), Some(0x2222));
        }
    }
}

#[cfg(target_arch = "aarch64")]
pub use arm64::{CompiledBlock, NativeDispatchTable, host_has_asimd_fp16};

#[cfg(test)]
mod tests {
    use crate::native_lowering::lower_block;
    use crate::translator::{decode_a64, TranslationBlock};

    #[test]
    fn cache_contains_directly_lowered_integer_machine_code() {
        let decoded = vec![
            decode_a64(0x1000, 0xD280_0020).unwrap(), // MOVZ X0,#1
            decode_a64(0x1004, 0x9100_0400).unwrap(), // ADD X0,X0,#1
        ];
        let block = TranslationBlock { guest_start: 0x1000, instructions: decoded, direct_link_target: None };
        let words = lower_block(&block).unwrap();
        assert!(words.contains(&0x9100_0529)); // ADD X9,X9,#1：host A64 ALU 指令
        assert!(!words.contains(&0xD61F_0200)); // 不得跳回旧版整块 dispatcher trampoline
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn link_cell_release_bind_and_unlink_updates_native_entry() {
        use crate::code_cache::CompiledBlock;
        use std::sync::Arc;
        let instruction = decode_a64(0x1000, 0x1400_0004).unwrap(); // B 0x1010
        let block = Arc::new(TranslationBlock { guest_start: 0x1000, instructions: vec![instruction], direct_link_target: Some(0x1010) });
        let mut compiled = CompiledBlock::compile(block).unwrap();
        let entry = compiled.entry_address();
        assert_eq!(compiled.linked_entry(0x1010), Some(0));
        compiled.bind_target(0x1010, entry);
        assert_eq!(compiled.linked_entry(0x1010), Some(entry));
        compiled.unlink_target(0x1010);
        assert_eq!(compiled.linked_entry(0x1010), Some(0));
    }

    #[test]
    fn scalar_fp_block_contains_host_fadd() {
        let insn = decode_a64(0x2000, 0x1E22_2820).unwrap();
        let block = TranslationBlock { guest_start: 0x2000, instructions: vec![insn], direct_link_target: None };
        let words = lower_block(&block).unwrap();
        assert!(words.contains(&0x1E21_2800)); // FADD S0,S0,S1
    }
}
