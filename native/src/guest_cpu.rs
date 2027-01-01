//! First CPU execution path connected to the real GuestSystemBus.
//!
//! Unlike the Stage-1 ELF runner (which still uses its legacy contiguous RAM),
//! this machine path fetches instructions through Stage-1 translation, routes
//! data accesses through GuestSystemBus, exposes EL1 system-register state,
//! services TLBI operations, and enters the Guest EL1 exception vectors.
//! The current interpreter subset is a bring-up path; native JIT TB execution
//! has not yet been retargeted to this bus/MMU context.

use crate::arm64_mmu::{
    Arm64Stage1Mmu, MmuAccess, MmuPrivilege, TranslationFault, TranslationFaultKind,
    TranslationRegisters,
};
use crate::gicv3::{
    ICC_BPR1_EL1, ICC_CTLR_EL1, ICC_HPPIR1_EL1, ICC_IAR1_EL1,
    ICC_IGRPEN1_EL1, ICC_PMR_EL1, ICC_SRE_EL1, ICC_EOIR1_EL1,
};
use crate::guest_bus::{GuestBusError, GuestSystemBus};
use crate::guest_exception::{GuestExceptionClass, GuestExceptionEngine, GuestFaultKind, GuestPrivilegeState};
use crate::translator::{decode_a64, CpuState, Operation, SysException};
use crate::psci::{dispatch as dispatch_psci, PsciAction};
use crate::guest_timer::{
    el0_timer_access_allowed, is_read_only_timer_sysreg, is_timer_sysreg, GenericTimer,
    CNTKCTL_EL1,
};
use std::sync::atomic::{fence, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestCpuStop {
    Executed,
    ExceptionEntered,
    WaitingForInterrupt,
    Halted,
    CpuOff,
    SystemOff,
    SystemReset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestCpuError {
    FetchTranslation(TranslationFault),
    DataTranslation { fault: TranslationFault, size: u8 },
    DataBus { virtual_address: u64, size: u8, write: bool, source: GuestBusError },
    Bus(GuestBusError),
    Decode { pc: u64, word: u32 },
    UnsupportedOperation { pc: u64, operation: &'static str },
    Exception(String),
    StepLimit,
}

impl From<GuestBusError> for GuestCpuError {
    fn from(value: GuestBusError) -> Self { Self::Bus(value) }
}

pub struct GuestCpu {
    pub core: CpuState,
    pub privilege: GuestPrivilegeState,
    pub mmu: Arm64Stage1Mmu,
    pub exceptions: GuestExceptionEngine,
    pub timer: GenericTimer,
    /// Selects the PSCI conduit advertised by the platform FADT.
    pub psci_use_hvc: bool,
    pub steps: u64,
}

impl Default for GuestCpu {
    fn default() -> Self {
        Self {
            core: CpuState::default(),
            privilege: GuestPrivilegeState::default(),
            mmu: Arm64Stage1Mmu::new(),
            exceptions: GuestExceptionEngine::default(),
            timer: GenericTimer::new(),
            psci_use_hvc: false,
            steps: 0,
        }
    }
}

impl GuestCpu {
    pub fn new(entry_pc: u64, current_el: u8) -> Self {
        let mut cpu = Self::default();
        cpu.core.pc = entry_pc;
        cpu.privilege.current_el = current_el.min(1);
        cpu.privilege.pstate = if current_el == 0 { 0 } else { 0x3C5 };
        if current_el == 0 {
            cpu.privilege.sp_el0 = cpu.core.sp;
        } else {
            cpu.privilege.sp_el1 = cpu.core.sp;
        }
        cpu
    }

    pub fn step(&mut self, bus: &GuestSystemBus) -> Result<GuestCpuStop, GuestCpuError> {
        self.timer.update_interrupts(bus);
        if self.core.halted && !self.irq_unmasked_pending(bus) {
            return Ok(GuestCpuStop::Halted);
        }
        if self.irq_unmasked_pending(bus) {
            // GIC acknowledge is architecturally performed by the guest's
            // ICC_IAR1_EL1 read in the exception handler, not by IRQ sampling.
            self.enter_exception(bus, GuestExceptionClass::Irq, None, None, 0, false)?;
            return Ok(GuestCpuStop::ExceptionEntered);
        }

        let pc = self.core.pc;
        if pc & 3 != 0 {
            self.enter_exception(
                bus,
                GuestExceptionClass::Synchronous,
                Some(GuestFaultKind::PcAlignmentFault),
                None,
                4,
                false,
            )?;
            return Ok(GuestCpuStop::ExceptionEntered);
        }
        let regs = TranslationRegisters::from_sysregs(&self.core.sysregs);
        let privilege = if self.privilege.current_el == 0 { MmuPrivilege::El0 } else { MmuPrivilege::El1 };
        let instruction_pa = match self.mmu.translate(bus, regs, pc, MmuAccess::Execute, privilege) {
            Ok(pa) => pa,
            Err(fault) => {
                self.enter_exception(
                    bus,
                    GuestExceptionClass::Synchronous,
                    Some(GuestFaultKind::InstructionAbort { fsc: fault_status_code(fault) }),
                    Some(pc),
                    4,
                    false,
                )?;
                return Ok(GuestCpuStop::ExceptionEntered);
            }
        };
        let word = match bus.read_u32(instruction_pa) {
            Ok(word) => word,
            Err(_) => {
                self.enter_exception(
                    bus,
                    GuestExceptionClass::Synchronous,
                    Some(GuestFaultKind::InstructionAbort { fsc: 0x10 }),
                    Some(pc),
                    4,
                    false,
                )?;
                return Ok(GuestCpuStop::ExceptionEntered);
            }
        };
        let decoded = match decode_a64(pc, word) {
            Ok(instruction) => instruction,
            Err(_) => {
                self.core.pc = pc;
                self.enter_exception(
                    bus,
                    GuestExceptionClass::Synchronous,
                    Some(GuestFaultKind::UndefinedInstruction),
                    None,
                    0,
                    false,
                )?;
                return Ok(GuestCpuStop::ExceptionEntered);
            }
        };

        self.core.pc = pc.wrapping_add(4);
        self.core.instruction_count = self.core.instruction_count.wrapping_add(1);
        self.steps = self.steps.wrapping_add(1);
        let result = self.execute_operation(bus, pc, decoded.op);
        match result {
            Ok(GuestCpuStop::Executed) => Ok(GuestCpuStop::Executed),
            Ok(other) => Ok(other),
            Err(GuestCpuError::DataTranslation { fault, size }) => {
                self.core.pc = pc; // Abort ELR points at the faulting instruction for retry.
                let is_write = fault.access == MmuAccess::Write;
                self.enter_exception(
                    bus,
                    GuestExceptionClass::Synchronous,
                    Some(GuestFaultKind::DataAbort { fsc: fault_status_code(fault) }),
                    Some(fault.virtual_address),
                    size,
                    is_write,
                )?;
                Ok(GuestCpuStop::ExceptionEntered)
            }
            Err(GuestCpuError::DataBus { virtual_address, size, write, .. }) => {
                self.core.pc = pc;
                self.enter_exception(
                    bus,
                    GuestExceptionClass::Synchronous,
                    Some(GuestFaultKind::DataAbort { fsc: 0x10 }),
                    Some(virtual_address),
                    size,
                    write,
                )?;
                Ok(GuestCpuStop::ExceptionEntered)
            }
            Err(GuestCpuError::Bus(_)) => {
                self.core.pc = pc;
                self.enter_exception(
                    bus,
                    GuestExceptionClass::Synchronous,
                    Some(GuestFaultKind::DataAbort { fsc: 0x10 }),
                    None,
                    8,
                    false,
                )?;
                Ok(GuestCpuStop::ExceptionEntered)
            }
            Err(error) => Err(error),
        }
    }

    pub fn run(&mut self, bus: &GuestSystemBus, max_steps: u64) -> Result<GuestCpuStop, GuestCpuError> {
        for _ in 0..max_steps {
            let state = self.step(bus)?;
            if state != GuestCpuStop::Executed { return Ok(state); }
        }
        Err(GuestCpuError::StepLimit)
    }

    pub(crate) fn execute_operation(&mut self, bus: &GuestSystemBus, pc: u64, op: Operation) -> Result<GuestCpuStop, GuestCpuError> {
        match op {
            Operation::AddSubImm { sf, sub, set_flags, rd, rn, imm } => {
                let left = self.read_reg(rn, !set_flags) & width_mask(sf);
                let mask = width_mask(sf);
                let result = if sub { left.wrapping_sub(imm) } else { left.wrapping_add(imm) } & mask;
                if set_flags { self.set_arithmetic_flags(left, imm, result, sf, sub); }
                self.write_reg(rd, result, sf, !set_flags);
            }
            Operation::AddSubReg { sf, sub, set_flags, rd, rn, rm, shift, amount } => {
                let bits = if sf { 64 } else { 32 };
                let left = self.read_reg(rn, false) & width_mask(sf);
                let right = shift_value(self.read_reg(rm, false), shift, amount, bits) & width_mask(sf);
                let result = if sub { left.wrapping_sub(right) } else { left.wrapping_add(right) } & width_mask(sf);
                if set_flags { self.set_arithmetic_flags(left, right, result, sf, sub); }
                self.write_reg(rd, result, sf, false);
            }
            Operation::LogicalReg { sf, opc, invert_rm, rd, rn, rm, shift, amount } => {
                let bits = if sf { 64 } else { 32 };
                let mask = width_mask(sf);
                let left = self.read_reg(rn, false) & mask;
                let mut right = shift_value(self.read_reg(rm, false), shift, amount, bits) & mask;
                if invert_rm { right = !right & mask; }
                let result = match opc { 0 => left & right, 1 => left | right, 2 => left ^ right, 3 => left & right, _ => 0 } & mask;
                if opc == 3 { self.set_nz(result, sf); }
                self.write_reg(rd, result, sf, false);
            }
            Operation::LogicalImm { sf, opc, rd, rn, mask } => {
                let lhs = self.read_reg(rn, false) & width_mask(sf);
                let rhs = mask & width_mask(sf);
                let result = match opc { 0 => lhs & rhs, 1 => lhs | rhs, 2 => lhs ^ rhs, 3 => lhs & rhs, _ => 0 };
                if opc == 3 { self.set_nz(result, sf); }
                self.write_reg(rd, result, sf, false);
            }
            Operation::MoveWide { sf, kind, rd, imm, shift } => {
                let mask = width_mask(sf);
                let part = (u64::from(imm)) << shift;
                let old = self.read_reg(rd, false);
                let value = match kind { 0 => !part, 2 => part, 3 => (old & !(0xFFFFu64 << shift)) | part, _ => part } & mask;
                self.write_reg(rd, value, sf, false);
            }
            Operation::LoadImm { rd, value } => self.write_reg(rd, value, true, false),
            Operation::Adr { page, rd, offset } => {
                let base = if page { pc & !0xFFF } else { pc };
                let delta = if page { offset.wrapping_shl(12) as u64 } else { offset as u64 };
                self.write_reg(rd, base.wrapping_add(delta), true, false);
            }
            Operation::Branch { offset, link } => {
                if link { self.core.x[30] = pc.wrapping_add(4); }
                self.core.pc = pc.wrapping_add_signed(offset);
                return Ok(GuestCpuStop::Executed);
            }
            Operation::BranchCond { offset, cond } => {
                if condition_passed(self.core.nzcv, cond) { self.core.pc = pc.wrapping_add_signed(offset); }
            }
            Operation::CompareBranch { sf, nonzero, rt, offset } => {
                if (self.read_reg(rt, false) & width_mask(sf) != 0) == nonzero { self.core.pc = pc.wrapping_add_signed(offset); }
            }
            Operation::TestBranch { nonzero, rt, bit, offset } => {
                if (((self.read_reg(rt, false) >> bit) & 1) != 0) == nonzero { self.core.pc = pc.wrapping_add_signed(offset); }
            }
            Operation::LoadStoreUnsigned { size, load, rt, rn, offset } => {
                let bytes = 1usize << size;
                let address = self.read_base(rn).wrapping_add(offset);
                if load {
                    let value = self.load_virtual(bus, address, bytes)?;
                    self.write_reg(rt, value, size == 3, false);
                } else {
                    let value = self.read_reg(rt, false);
                    self.store_virtual(bus, address, bytes, value)?;
                }
            }
            Operation::LoadStoreUnscaled { size, load, rt, rn, offset, mode } => {
                let bytes = 1usize << size;
                let base = self.read_base(rn);
                let address = if mode == 1 { base } else { base.wrapping_add_signed(offset) };
                if load {
                    let value = self.load_virtual(bus, address, bytes)?;
                    self.write_reg(rt, value, size == 3, false);
                    if mode == 1 || mode == 3 { self.write_reg(rn, base.wrapping_add_signed(offset), true, true); }
                } else {
                    let value = self.read_reg(rt, false);
                    self.store_virtual(bus, address, bytes, value)?;
                    if mode == 1 || mode == 3 { self.write_reg(rn, base.wrapping_add_signed(offset), true, true); }
                }
            }
            Operation::BranchReg { kind, rn } => {
                if kind == 2 { self.core.x[30] = pc.wrapping_add(4); }
                self.core.pc = self.read_reg(rn, false);
            }
            Operation::SystemReg { read, rt, key } => self.access_sysreg(bus, read, rt, key)?,
            Operation::TlbInvalidate { kind, rt } => {
                let operand = self.read_reg(rt, false);
                let asid = (operand >> 48) as u16;
                // Complete prior guest table writes before invalidating, then
                // publish the invalidation before subsequent translated access.
                fence(Ordering::SeqCst);
                match kind {
                    0 | 1 | 6 | 7 => self.mmu.invalidate_all(),
                    2 | 3 => self.mmu.invalidate_asid(asid),
                    4 | 5 => self.mmu.invalidate_va(operand & 0x00FF_FFFF_FFFF_F000, asid),
                    _ => return Err(GuestCpuError::UnsupportedOperation { pc, operation: "TLBI variant" }),
                }
                fence(Ordering::SeqCst);
            }
            Operation::ExceptionReturn => {
                self.exceptions.eret(&mut self.core, &mut self.privilege)
                    .map_err(|error| GuestCpuError::Exception(format!("ERET failed: {error:?}")))?;
            }
            Operation::Exception(SysException::Smc(imm)) if imm == 0 && !self.psci_use_hvc && self.privilege.current_el == 1 => {
                return Ok(self.handle_psci_call());
            }
            Operation::Exception(SysException::Hvc(imm)) if imm == 0 && self.psci_use_hvc && self.privilege.current_el == 1 => {
                return Ok(self.handle_psci_call());
            }
            Operation::Exception(exception) => {
                let (fault, imm) = match exception {
                    SysException::Svc(imm) => (GuestFaultKind::Svc(imm), imm),
                    SysException::Hvc(imm) => (GuestFaultKind::Hvc(imm), imm),
                    SysException::Smc(imm) => (GuestFaultKind::Smc(imm), imm),
                    SysException::Brk(imm) => (GuestFaultKind::Breakpoint(imm), imm),
                    SysException::Hlt(imm) => {
                        self.core.halted = true;
                        let _ = imm;
                        return Ok(GuestCpuStop::Halted);
                    }
                };
                let _ = imm;
                self.enter_exception(bus, GuestExceptionClass::Synchronous, Some(fault), None, 0, false)?;
                return Ok(GuestCpuStop::ExceptionEntered);
            }
            Operation::Barrier { kind, .. } => {
                match kind { 0 | 1 | 2 => fence(Ordering::SeqCst), _ => {} }
            }
            Operation::Hint { kind } => match kind {
                1 | 2 => { self.core.halted = true; return Ok(GuestCpuStop::WaitingForInterrupt); }
                0 | 3 | 4 => {}
                _ => return Err(GuestCpuError::UnsupportedOperation { pc, operation: "hint" }),
            },
            Operation::FpArithmetic { .. } => return Err(GuestCpuError::UnsupportedOperation { pc, operation: "scalar FP in machine bridge" }),
            Operation::AdvSimd { .. } => return Err(GuestCpuError::UnsupportedOperation { pc, operation: "AdvSIMD in machine bridge" }),
            Operation::ExclusiveLoad { .. } | Operation::ExclusiveStore { .. }
            | Operation::AtomicRmw { .. } | Operation::AtomicCas { .. } => {
                return Err(GuestCpuError::UnsupportedOperation { pc, operation: "exclusive/LSE in machine bridge" });
            }
        }
        Ok(GuestCpuStop::Executed)
    }

    fn load_virtual(&mut self, bus: &GuestSystemBus, va: u64, size: usize) -> Result<u64, GuestCpuError> {
        let segments = self.translate_data_segments(bus, va, size, MmuAccess::Read)?;
        let mut bytes = [0u8; 8];
        let mut offset = 0usize;
        for (physical, length) in segments.iter().copied() {
            bus.read_physical(physical, &mut bytes[offset..offset + length]).map_err(|source| GuestCpuError::DataBus {
                virtual_address: va.wrapping_add(offset as u64), size: size as u8, write: false, source,
            })?;
            offset += length;
        }
        Ok(u64::from_le_bytes(bytes))
    }

    fn store_virtual(&mut self, bus: &GuestSystemBus, va: u64, size: usize, value: u64) -> Result<(), GuestCpuError> {
        // Translate every page segment before writing any bytes. If a later
        // page faults, the instruction cannot leave a partially committed RAM
        // store in the first page.
        let segments = self.translate_data_segments(bus, va, size, MmuAccess::Write)?;
        let bytes = value.to_le_bytes();
        let mut offset = 0usize;
        for (physical, length) in segments.iter().copied() {
            bus.write_physical(physical, &bytes[offset..offset + length]).map_err(|source| GuestCpuError::DataBus {
                virtual_address: va.wrapping_add(offset as u64), size: size as u8, write: true, source,
            })?;
            offset += length;
        }
        Ok(())
    }

    fn translate_data_segments(
        &mut self,
        bus: &GuestSystemBus,
        va: u64,
        size: usize,
        access: MmuAccess,
    ) -> Result<Vec<(u64, usize)>, GuestCpuError> {
        if size == 0 || size > 8 {
            return Err(GuestCpuError::UnsupportedOperation { pc: self.core.pc, operation: "invalid scalar memory width" });
        }
        // SCTLR_EL1.A enables alignment checking for scalar data accesses. The
        // guest must receive an Alignment fault before any physical bus side
        // effect; unaligned accesses remain supported when A is clear.
        if self.core.sysregs.get(&0xC080).copied().unwrap_or(0) & (1 << 1) != 0
            && va & (size as u64 - 1) != 0
        {
            return Err(GuestCpuError::DataTranslation {
                fault: TranslationFault {
                    kind: TranslationFaultKind::Alignment,
                    level: 0,
                    virtual_address: va,
                    access,
                },
                size: size as u8,
            });
        }
        let mut segments = Vec::with_capacity(2);
        let mut offset = 0usize;
        while offset < size {
            let current_va = va.checked_add(offset as u64).ok_or_else(|| GuestCpuError::DataTranslation {
                fault: TranslationFault {
                    kind: TranslationFaultKind::AddressSize,
                    level: 0,
                    virtual_address: va,
                    access,
                },
                size: size as u8,
            })?;
            let page_remaining = 4096usize - (current_va as usize & 0xFFF);
            let length = page_remaining.min(size - offset);
            let physical = self.translate_data(bus, current_va, access, size as u8)?;
            segments.push((physical, length));
            offset += length;
        }
        Ok(segments)
    }

    fn translate_data(&mut self, bus: &GuestSystemBus, va: u64, access: MmuAccess, size: u8) -> Result<u64, GuestCpuError> {
        self.mmu.translate(
            bus,
            TranslationRegisters::from_sysregs(&self.core.sysregs),
            va,
            access,
            if self.privilege.current_el == 0 {
                MmuPrivilege::El0
            } else if self.privilege.pstate & (1 << 22) != 0 {
                MmuPrivilege::El1Pan
            } else {
                MmuPrivilege::El1
            },
        ).map_err(|fault| GuestCpuError::DataTranslation { fault, size })
    }

    fn access_sysreg(&mut self, bus: &GuestSystemBus, read: bool, rt: u8, key: u16) -> Result<(), GuestCpuError> {
        let fault_pc = self.core.pc.wrapping_sub(4);
        if is_timer_sysreg(key) {
            let cntkctl = *self.core.sysregs.get(&CNTKCTL_EL1).unwrap_or(&0);
            if self.privilege.current_el == 0 && !el0_timer_access_allowed(key, read, cntkctl) {
                self.core.pc = fault_pc;
                self.enter_exception(
                    bus,
                    GuestExceptionClass::Synchronous,
                    Some(GuestFaultKind::SystemRegisterTrap),
                    None,
                    0,
                    false,
                )?;
                return Ok(());
            }
            if read {
                let value = self.timer.read_sysreg(key).unwrap_or(0);
                self.write_reg(rt, value, true, false);
            } else {
                let value = self.read_reg(rt, false);
                if is_read_only_timer_sysreg(key) || !self.timer.write_sysreg(key, value) {
                    self.core.pc = fault_pc;
                    self.enter_exception(
                        bus,
                        GuestExceptionClass::Synchronous,
                        Some(GuestFaultKind::UndefinedInstruction),
                        None,
                        0,
                        false,
                    )?;
                } else {
                    self.timer.update_interrupts(bus);
                }
            }
            return Ok(());
        }

        if self.privilege.current_el == 0 && (key != 0xC212 || !read) {
            self.core.pc = fault_pc;
            self.enter_exception(
                bus,
                GuestExceptionClass::Synchronous,
                Some(GuestFaultKind::SystemRegisterTrap),
                None,
                0,
                false,
            )?;
            return Ok(());
        }
        if !supported_sysreg(key) {
            self.core.pc = fault_pc;
            self.enter_exception(
                bus,
                GuestExceptionClass::Synchronous,
                Some(GuestFaultKind::UndefinedInstruction),
                None,
                0,
                false,
            )?;
            return Ok(());
        }
        if is_write_only_sysreg(key) && read {
            self.core.pc = fault_pc;
            self.enter_exception(
                bus,
                GuestExceptionClass::Synchronous,
                Some(GuestFaultKind::UndefinedInstruction),
                None,
                0,
                false,
            )?;
            return Ok(());
        }
        if is_read_only_sysreg(key) && !read {
            self.core.pc = fault_pc;
            self.enter_exception(
                bus,
                GuestExceptionClass::Synchronous,
                Some(GuestFaultKind::UndefinedInstruction),
                None,
                0,
                false,
            )?;
            return Ok(());
        }
        if is_gic_sysreg(key) && !bus.gic_sysreg_access_enabled() {
            self.core.pc = fault_pc;
            self.enter_exception(
                bus,
                GuestExceptionClass::Synchronous,
                Some(GuestFaultKind::SystemRegisterTrap),
                None,
                0,
                false,
            )?;
            return Ok(());
        }
        if read {
            let value = match key {
                0xC212 => u64::from(self.privilege.current_el) << 2, // CurrentEL.
                0xC208 => {
                    if self.privilege.current_el == 1 && (self.privilege.pstate & 1) == 0 {
                        self.core.sp
                    } else {
                        self.privilege.sp_el0
                    }
                }
                0xC210 => self.privilege.pstate & 1, // SPSel
                0xC000 => 0x410F_D034,
                0xC005 => 0xC000_0000, // MPIDR_EL1: RES1 + U (uniprocessor), all Aff fields zero.
                0xC020 | 0xC021 | 0xC028 | 0xC029 | 0xC030 | 0xC031 | 0xC038 | 0xC039 | 0xC040 | 0xC041 | 0xC042 => 0,
                ICC_PMR_EL1 | ICC_BPR1_EL1 | ICC_IAR1_EL1 | ICC_HPPIR1_EL1 | ICC_CTLR_EL1 | ICC_SRE_EL1 | ICC_IGRPEN1_EL1 => {
                    bus.gic_read_sysreg(key).unwrap_or(0)
                }
                _ => *self.core.sysregs.get(&key).unwrap_or(&0),
            };
            self.write_reg(rt, value, true, false);
        } else {
            let value = self.read_reg(rt, false);
            match key {
                0xC208 => {
                    self.privilege.sp_el0 = value;
                    if self.privilege.current_el == 1 && (self.privilege.pstate & 1) == 0 {
                        self.core.sp = value;
                    }
                }
                0xC210 => {
                    let old_sel = self.privilege.pstate & 1;
                    let new_sel = value & 1;
                    if old_sel != new_sel {
                        if old_sel == 0 { self.privilege.sp_el0 = self.core.sp; }
                        else { self.privilege.sp_el1 = self.core.sp; }
                        self.core.sp = if new_sel == 0 { self.privilege.sp_el0 } else { self.privilege.sp_el1 };
                        self.privilege.pstate = (self.privilege.pstate & !1) | new_sel;
                    }
                }
                ICC_PMR_EL1 | ICC_BPR1_EL1 | ICC_SRE_EL1 | ICC_IGRPEN1_EL1 | ICC_EOIR1_EL1 => {
                    if !bus.gic_write_sysreg(key, value) {
                        self.core.pc = fault_pc;
                        self.enter_exception(
                            bus,
                            GuestExceptionClass::Synchronous,
                            Some(GuestFaultKind::UndefinedInstruction),
                            None,
                            0,
                            false,
                        )?;
                    }
                }
                0xC212 => unreachable!("CurrentEL writes were rejected above"),
                _ => {
                    self.core.sysregs.insert(key, value);
                    if matches!(key, 0xC080 | 0xC100 | 0xC101 | 0xC102 | 0xC510) {
                        self.mmu.invalidate_all();
                    }
                }
            }
        }
        Ok(())
    }

    fn handle_psci_call(&mut self) -> GuestCpuStop {
        let result = dispatch_psci(
            self.core.x[0],
            [self.core.x[1], self.core.x[2], self.core.x[3]],
            0, // The current virtual machine contains only MPIDR 0.
        );
        self.core.x[0] = result.value as u64;
        match result.action {
            PsciAction::None => GuestCpuStop::Executed,
            PsciAction::CpuSuspend => {
                self.core.halted = true;
                GuestCpuStop::WaitingForInterrupt
            }
            PsciAction::CpuOff => {
                self.core.halted = true;
                GuestCpuStop::CpuOff
            }
            PsciAction::SystemOff => {
                self.core.halted = true;
                GuestCpuStop::SystemOff
            }
            PsciAction::SystemReset => {
                self.core.halted = true;
                GuestCpuStop::SystemReset
            }
        }
    }

    fn enter_exception(
        &mut self,
        bus: &GuestSystemBus,
        class: GuestExceptionClass,
        fault: Option<GuestFaultKind>,
        far: Option<u64>,
        access_size: u8,
        write: bool,
    ) -> Result<(), GuestCpuError> {
        self.exceptions.enter(&mut self.core, &mut self.privilege, class, fault, far, access_size, write)
            .map_err(|error| GuestCpuError::Exception(format!("exception entry failed: {error:?}")))?;
        let _ = bus;
        Ok(())
    }

    fn irq_unmasked_pending(&self, bus: &GuestSystemBus) -> bool {
        self.privilege.pstate & (1 << 7) == 0 && bus.gic_has_pending()
    }

    fn read_reg(&self, register: u8, sp_allowed: bool) -> u64 {
        match register { 31 if sp_allowed => self.core.sp, 31 => 0, index => self.core.x[index as usize] }
    }

    fn read_base(&self, register: u8) -> u64 { self.read_reg(register, true) }

    fn write_reg(&mut self, register: u8, value: u64, sf: bool, sp_allowed: bool) {
        if register == 31 {
            if sp_allowed { self.core.sp = if sf { value } else { value as u32 as u64 }; }
        } else {
            self.core.x[register as usize] = if sf { value } else { value as u32 as u64 };
        }
    }

    fn set_nz(&mut self, value: u64, sf: bool) {
        let value = value & width_mask(sf);
        self.core.nzcv = 0;
        if value == 0 { self.core.nzcv |= 1 << 30; }
        if (if sf { value >> 63 } else { value >> 31 }) & 1 != 0 { self.core.nzcv |= 1 << 31; }
    }

    fn set_arithmetic_flags(&mut self, left: u64, right: u64, result: u64, sf: bool, subtract: bool) {
        let bits = if sf { 64 } else { 32 };
        let sign = 1u64 << (bits - 1);
        let mask = width_mask(sf);
        let a = left & mask;
        let b = right & mask;
        self.core.nzcv = 0;
        if result & sign != 0 { self.core.nzcv |= 1 << 31; }
        if result == 0 { self.core.nzcv |= 1 << 30; }
        if subtract {
            if a >= b { self.core.nzcv |= 1 << 29; }
            if ((a ^ b) & (a ^ result) & sign) != 0 { self.core.nzcv |= 1 << 28; }
        } else {
            let wide = (a as u128) + (b as u128);
            if (wide >> bits) & 1 != 0 { self.core.nzcv |= 1 << 29; }
            if (!(a ^ b) & (a ^ result) & sign) != 0 { self.core.nzcv |= 1 << 28; }
        }
    }
}

fn is_gic_sysreg(key: u16) -> bool {
    matches!(key, ICC_PMR_EL1 | ICC_BPR1_EL1 | ICC_IAR1_EL1 | ICC_HPPIR1_EL1
        | ICC_CTLR_EL1 | ICC_SRE_EL1 | ICC_IGRPEN1_EL1 | ICC_EOIR1_EL1)
}

fn supported_sysreg(key: u16) -> bool {
    matches!(key,
        0xC000 | 0xC005 | 0xC020 | 0xC021 | 0xC028 | 0xC029 | 0xC030 | 0xC031
        | 0xC038 | 0xC039 | 0xC040 | 0xC041 | 0xC042
        | 0xC080 | 0xC081 | 0xC082 | 0xC100 | 0xC101 | 0xC102
        | 0xC200 | 0xC201 | 0xC208 | 0xC210 | 0xC212 | 0xC290 | 0xC300
        | 0xC510 | 0xC600 | CNTKCTL_EL1
    ) || is_timer_sysreg(key) || is_gic_sysreg(key)
}

fn is_write_only_sysreg(key: u16) -> bool {
    matches!(key, ICC_EOIR1_EL1)
}

fn is_read_only_sysreg(key: u16) -> bool {
    matches!(key, 0xC000 | 0xC005 | 0xC020 | 0xC021 | 0xC028 | 0xC029
        | 0xC030 | 0xC031 | 0xC038 | 0xC039 | 0xC040 | 0xC041 | 0xC042
        | 0xC212 | ICC_IAR1_EL1 | ICC_HPPIR1_EL1 | ICC_CTLR_EL1)
}

fn fault_status_code(fault: TranslationFault) -> u8 {
    match fault.kind {
        TranslationFaultKind::AddressSize => fault.level & 0x3,
        TranslationFaultKind::Translation => 0x04 + (fault.level & 0x3),
        TranslationFaultKind::AccessFlag => 0x08 + (fault.level & 0x3),
        TranslationFaultKind::Permission => 0x0C + (fault.level & 0x3),
        TranslationFaultKind::Alignment => 0x21,
        TranslationFaultKind::ExternalAbort => 0x10,
        TranslationFaultKind::UnsupportedConfiguration => 0x10,
    }
}

fn width_mask(sf: bool) -> u64 { if sf { u64::MAX } else { u32::MAX as u64 } }

fn shift_value(value: u64, kind: u8, amount: u8, width: u8) -> u64 {
    let mask = if width == 64 { u64::MAX } else { u32::MAX as u64 };
    let value = value & mask;
    let amount = u32::from(amount) % u32::from(width);
    match kind {
        0 => value.wrapping_shl(amount) & mask,
        1 => value >> amount,
        2 => if width == 64 { ((value as i64) >> amount) as u64 } else { ((value as u32 as i32) >> amount) as u32 as u64 },
        3 => value.rotate_right(amount),
        _ => value,
    }
}

fn condition_passed(nzcv: u32, condition: u8) -> bool {
    let n = nzcv >> 31 != 0;
    let z = nzcv >> 30 & 1 != 0;
    let c = nzcv >> 29 & 1 != 0;
    let v = nzcv >> 28 & 1 != 0;
    match condition {
        0 => z, 1 => !z, 2 => c, 3 => !c, 4 => n, 5 => !n,
        6 => v, 7 => !v, 8 => c && !z, 9 => !c || z,
        10 => n == v, 11 => n != v, 12 => !z && n == v, 13 => z || n != v,
        14 => true, _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_device::{BlockDevice, BlockError, BlockGeometry};
    use crate::gicv3::{GicV3, GICD_BASE};
    use crate::guest_bus::{GuestPciRootComplex, GuestSystemBus};
    use crate::guest_memory::GuestRam;
    use crate::nvme::NvmeController;
    use crate::pci_nvme::PciNvmeFunction;
    use std::sync::{Arc, Mutex};

    struct TestDisk;
    impl BlockDevice for TestDisk {
        fn geometry(&self) -> BlockGeometry { BlockGeometry { capacity_bytes: 4096, sector_size: 512, sector_count: 8, writable: false } }
        fn read_sectors(&self, _lba: u64, out: &mut [u8]) -> Result<(), BlockError> { out.fill(0); Ok(()) }
        fn write_sectors(&self, _lba: u64, _input: &[u8]) -> Result<(), BlockError> { Err(BlockError::ReadOnly) }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn machine_bus() -> GuestSystemBus {
        let ram = Arc::new(GuestRam::new(0, 0x20_0000).unwrap());
        let gic = Arc::new(Mutex::new(GicV3::new()));
        let sink: Arc<dyn crate::nvme::NvmeInterruptSink> = gic.clone();
        let controller = NvmeController::new(ram.clone(), Arc::new(TestDisk), Some(sink));
        let pci = GuestPciRootComplex::new(PciNvmeFunction::new(controller));
        GuestSystemBus::new_with_gic(ram, pci, Some(gic)).unwrap()
    }

    #[test]
    fn guest_cpu_fetch_and_load_routes_through_ecam_bus() {
        let bus = machine_bus();
        let ram = bus.ram();
        // LDR W0, [X1]; STR W0, [X2]
        ram.write_bytes(0x1000, &0xB940_0020u32.to_le_bytes()).unwrap();
        ram.write_bytes(0x1004, &0xB900_0040u32.to_le_bytes()).unwrap();
        let mut cpu = GuestCpu::new(0x1000, 1);
        cpu.core.x[1] = crate::guest_bus::GUEST_ECAM_BASE + (1 << 15);
        cpu.core.x[2] = 0x2000;
        cpu.step(&bus).unwrap();
        cpu.step(&bus).unwrap();
        let mut observed = [0u8; 4];
        ram.read_bytes(0x2000, &mut observed).unwrap();
        assert_eq!(u32::from_le_bytes(observed), 0x0001_1D1D);
    }

    #[test]
    fn guest_cpu_mmu_translates_data_access_before_bus_routing() {
        let bus = machine_bus();
        let ram = bus.ram();
        // Four level table maps VA 0x4000_0000 -> PA 0x5000.
        ram.write_bytes(0x1000, &(0x2000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x2008, &(0x3000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x3000, &(0x4000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x4000, &(0x5000u64 | 3 | (1 << 10)).to_le_bytes()).unwrap();
        // Execute from the mapped VA page; data lives at VA + 0x100 / PA + 0x100.
        ram.write_bytes(0x5000, &0xB940_0020u32.to_le_bytes()).unwrap();
        ram.write_bytes(0x5100, &0xCAFE_BABEu32.to_le_bytes()).unwrap();
        let mut cpu = GuestCpu::new(0x4000_0000, 1);
        cpu.core.x[1] = 0x4000_0100;
        cpu.core.sysregs.insert(0xC080, 1); // SCTLR.M
        cpu.core.sysregs.insert(0xC102, 16 | (5 << 32));
        cpu.core.sysregs.insert(0xC100, 0x1000);
        cpu.core.sysregs.insert(0xC510, 0xFF); // AttrIdx 0 = normal WB memory.
        cpu.step(&bus).unwrap();
        assert_eq!(cpu.core.x[0] as u32, 0xCAFE_BABE);
    }

    fn configure_two_page_mapping(cpu: &mut GuestCpu, ram: &crate::guest_memory::GuestRam, map_second_page: bool) {
        // 4-level, 4 KiB Stage-1 walk: L0@0x1000 -> L1@0x2000
        // -> L2@0x3000 -> L3@0x4000. VA pages 0 and 0x1000 map
        // to non-contiguous PA pages 0x5000 and 0x6000.
        ram.write_bytes(0x1000, &(0x2000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x2000, &(0x3000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x3000, &(0x4000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x4000, &(0x5000u64 | 3 | (1 << 10)).to_le_bytes()).unwrap();
        if map_second_page {
            ram.write_bytes(0x4008, &(0x6000u64 | 3 | (1 << 10)).to_le_bytes()).unwrap();
        }
        cpu.core.sysregs.insert(0xC080, 1); // SCTLR_EL1.M
        cpu.core.sysregs.insert(0xC102, 16 | (5 << 32)); // 48-bit VA, 4K TG0, 48-bit PA
        cpu.core.sysregs.insert(0xC100, 0x1000); // TTBR0_EL1
        cpu.core.sysregs.insert(0xC510, 0xFF); // AttrIdx 0 = normal WB memory.
    }

    #[test]
    fn unaligned_scalar_load_and_store_split_across_noncontiguous_pages() {
        let bus = machine_bus();
        let ram = bus.ram();
        let mut cpu = GuestCpu::new(0x1000, 1);
        configure_two_page_mapping(&mut cpu, &ram, true);
        ram.write_bytes(0x5FFE, &[0xAA, 0xBB]).unwrap();
        ram.write_bytes(0x6000, &[0xCC, 0xDD, 0xEE, 0xFF, 0x11, 0x22]).unwrap();

        let loaded = cpu.load_virtual(&bus, 0x0FFE, 8).unwrap();
        assert_eq!(loaded, 0x2211_FFEE_DDCC_BBAA);

        cpu.store_virtual(&bus, 0x0FFE, 8, 0x8877_6655_4433_2211).unwrap();
        let mut first = [0u8; 2];
        let mut second = [0u8; 6];
        ram.read_bytes(0x5FFE, &mut first).unwrap();
        ram.read_bytes(0x6000, &mut second).unwrap();
        assert_eq!(first, [0x11, 0x22]);
        assert_eq!(second, [0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
    }

    #[test]
    fn cross_page_store_pretranslates_all_pages_before_modifying_ram() {
        let bus = machine_bus();
        let ram = bus.ram();
        let mut cpu = GuestCpu::new(0x1000, 1);
        configure_two_page_mapping(&mut cpu, &ram, false);
        ram.write_bytes(0x5FFE, &[0xA5, 0x5A]).unwrap();

        let error = cpu.store_virtual(&bus, 0x0FFE, 8, u64::MAX).unwrap_err();
        assert!(matches!(error, GuestCpuError::DataTranslation { fault, size: 8 }
            if fault.virtual_address == 0x1000 && fault.access == MmuAccess::Write));
        let mut first = [0u8; 2];
        ram.read_bytes(0x5FFE, &mut first).unwrap();
        assert_eq!(first, [0xA5, 0x5A]);
    }

    #[test]
    fn sctlr_alignment_check_raises_data_abort_before_bus_access() {
        let bus = machine_bus();
        let ram = bus.ram();
        let mut cpu = GuestCpu::new(0x1000, 1);
        configure_two_page_mapping(&mut cpu, &ram, true);
        cpu.core.sysregs.insert(0xC080, 1 | (1 << 1)); // M=1, A=1.
        let result = cpu.load_virtual(&bus, 0x1001, 4);
        assert!(matches!(result, Err(GuestCpuError::DataTranslation { fault, size: 4 }
            if fault.kind == TranslationFaultKind::Alignment && fault.virtual_address == 0x1001)));
    }

    #[test]
    fn faulting_cross_page_cpu_store_enters_data_abort_without_partial_write() {
        let bus = machine_bus();
        let ram = bus.ram();
        let mut cpu = GuestCpu::new(0, 1);
        configure_two_page_mapping(&mut cpu, &ram, false);
        // STR X0, [X1], fetched from VA 0 -> PA 0x5000.
        ram.write_bytes(0x5000, &0xF900_0020u32.to_le_bytes()).unwrap();
        ram.write_bytes(0x5FFE, &[0xAA, 0xBB]).unwrap();
        cpu.core.x[0] = u64::MAX;
        cpu.core.x[1] = 0x0FFE;
        cpu.core.sysregs.insert(0xC600, 0x8000);
        assert_eq!(cpu.step(&bus).unwrap(), GuestCpuStop::ExceptionEntered);
        assert_eq!(cpu.core.pc, 0x8200);
        assert_eq!(cpu.core.sysregs.get(&0xC201), Some(&0)); // ELR_EL1 = faulting instruction.
        assert_eq!(cpu.core.sysregs.get(&0xC300), Some(&0x1000)); // FAR_EL1 = second page.
        assert_eq!((cpu.core.sysregs[&0xC290] >> 26) as u8, 0x25);
        assert_eq!(cpu.core.sysregs[&0xC290] & 0x3F, 0x07); // Translation fault, level 3 (missing L3 entry).
        assert_ne!((cpu.core.sysregs[&0xC290] >> 6) & 1, 0); // Write direction.
        let mut first = [0u8; 2];
        ram.read_bytes(0x5FFE, &mut first).unwrap();
        assert_eq!(first, [0xAA, 0xBB]);
    }

    #[test]
    fn guest_cpu_stage1_translation_routes_virtual_load_to_pci_ecam() {
        let bus = machine_bus();
        let ram = bus.ram();
        // TTBR0 page tables map VA 0x4000_0000 to executable RAM at 0x5000,
        // and the following VA page to the physical ECAM aperture.
        ram.write_bytes(0x1000, &(0x2000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x2008, &(0x3000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x3000, &(0x4000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x4000, &(0x5000u64 | 3 | (1 << 10)).to_le_bytes()).unwrap();
        ram.write_bytes(0x4008, &((crate::guest_bus::GUEST_ECAM_BASE + ((crate::guest_bus::GUEST_NVME_DEVICE as u64) << 15)) | 3 | (1 << 10)).to_le_bytes()).unwrap();
        ram.write_bytes(0x5000, &0xB940_0020u32.to_le_bytes()).unwrap(); // LDR W0, [X1]

        let mut cpu = GuestCpu::new(0x4000_0000, 1);
        cpu.core.x[1] = 0x4000_1000;
        cpu.core.sysregs.insert(0xC080, 1); // SCTLR_EL1.M
        cpu.core.sysregs.insert(0xC102, 16 | (5 << 32)); // 48-bit VA, 4 KiB TG0, 48-bit PA
        cpu.core.sysregs.insert(0xC100, 0x1000);
        cpu.core.sysregs.insert(0xC510, 0xFF); // Executable code page is Normal memory.

        assert_eq!(cpu.step(&bus).unwrap(), GuestCpuStop::Executed);
        assert_eq!(cpu.core.x[0] as u32, 0x0001_1D1D); // NVMe Vendor/Device ID via ECAM.
        assert_eq!(cpu.mmu.walks, 2); // One walk for code, one for the ECAM data page.
    }

    #[test]
    fn guest_cpu_tlbi_invalidates_translation_cache() {
        let mut cpu = GuestCpu::new(0, 1);
        cpu.mmu.walks = 4;
        cpu.mmu.invalidate_asid(7);
        assert_eq!(cpu.mmu.invalidations, 1);
        assert_eq!(cpu.core.pc, 0);
    }

    #[test]
    fn mpidr_el1_reports_single_processor_with_zero_affinity() {
        let bus = machine_bus();
        let mut cpu = GuestCpu::new(0x1000, 1);
        cpu.access_sysreg(&bus, true, 0, 0xC005).unwrap();
        assert_eq!(cpu.core.x[0], 0xC000_0000);
    }

    #[test]
    fn guest_gic_distributor_register_is_physically_addressable() {
        let bus = machine_bus();
        bus.write_u32(GICD_BASE + 0, 2).unwrap();
        assert_eq!(bus.read_u32(GICD_BASE + 0).unwrap(), 2);
    }
    #[test]
    fn psci_smc_is_intercepted_by_the_advertised_platform_conduit() {
        let bus = machine_bus();
        let mut cpu = GuestCpu::new(0x1000, 1);
        cpu.core.x[0] = crate::psci::PSCI_VERSION_FID as u64;
        assert_eq!(cpu.execute_operation(&bus, 0x1000, Operation::Exception(SysException::Smc(0))).unwrap(), GuestCpuStop::Executed);
        assert_eq!(cpu.core.x[0], crate::psci::PSCI_VERSION_1_1 as u64);

        cpu.core.x[0] = crate::psci::PSCI_SYSTEM_OFF_FID as u64;
        assert_eq!(cpu.execute_operation(&bus, 0x1004, Operation::Exception(SysException::Hvc(0))).unwrap(), GuestCpuStop::ExceptionEntered);
        assert_eq!(cpu.privilege.current_el, 1);
    }

    #[test]
    fn psci_system_off_and_reset_return_host_actions() {
        let bus = machine_bus();
        let mut cpu = GuestCpu::new(0x1000, 1);
        cpu.core.x[0] = crate::psci::PSCI_SYSTEM_OFF_FID as u64;
        assert_eq!(cpu.execute_operation(&bus, 0x1000, Operation::Exception(SysException::Smc(0))).unwrap(), GuestCpuStop::SystemOff);
        assert!(cpu.core.halted);

        let mut cpu = GuestCpu::new(0x1000, 1);
        cpu.core.x[0] = crate::psci::PSCI_SYSTEM_RESET_FID as u64;
        assert_eq!(cpu.execute_operation(&bus, 0x1000, Operation::Exception(SysException::Smc(0))).unwrap(), GuestCpuStop::SystemReset);
    }

    #[test]
    fn guest_irq_enters_el1_vector_then_guest_acknowledges_and_eois() {
        let bus = machine_bus();
        bus.write_u32(GICD_BASE + 0, 2).unwrap();
        bus.write_u32(GICD_BASE + 0x108, 1).unwrap(); // Enable SPI 64.
        bus.gic_write_sysreg(ICC_IGRPEN1_EL1, 1);
        bus.gic_raise_spi(64).unwrap();

        let mut cpu = GuestCpu::new(0x1000, 1);
        cpu.privilege.pstate &= !(1 << 7); // Unmask IRQ.
        cpu.core.sysregs.insert(0xC600, 0x8000); // VBAR_EL1.
        assert_eq!(cpu.step(&bus).unwrap(), GuestCpuStop::ExceptionEntered);
        assert_eq!(cpu.core.pc, 0x8280);
        cpu.access_sysreg(&bus, true, 0, ICC_IAR1_EL1).unwrap();
        assert_eq!(cpu.core.x[0], 64);
        cpu.access_sysreg(&bus, false, 0, ICC_EOIR1_EL1).unwrap();
        assert!(!bus.gic_has_pending());
    }

    #[test]
    fn timer_ppi_wakes_waiting_guest_and_enters_the_el1_irq_vector() {
        let bus = machine_bus();
        bus.write_u32(crate::gicv3::GICR_BASE + 0x1_0100, 1 << 30).unwrap();
        bus.gic_write_sysreg(ICC_IGRPEN1_EL1, 1);
        let mut cpu = GuestCpu::new(0x1000, 1);
        cpu.privilege.pstate &= !(1 << 7);
        cpu.core.sysregs.insert(0xC600, 0x8000);
        cpu.timer.set_physical_for_test(0, 1);
        assert_eq!(cpu.step(&bus).unwrap(), GuestCpuStop::ExceptionEntered);
        assert_eq!(cpu.core.pc, 0x8280);
        cpu.access_sysreg(&bus, true, 0, ICC_IAR1_EL1).unwrap();
        assert_eq!(cpu.core.x[0], 30);
    }

}
