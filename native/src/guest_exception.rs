//! Synchronous exception entry/return model for an AArch64 guest.
//!
//! The engine models EL0/EL1 AArch64 vector selection, ELR/SPSR/ESR/FAR state,
//! DAIF masking and ERET restoration. It is a single-security-state EL1 model;
//! EL2/EL3, AArch32 exceptions and full debug/SError syndrome detail are not
//! implemented and are reported as unsupported by the machine runner.

use crate::translator::{CpuState, SysException};

const SYSREG_SPSR_EL1: u16 = 0xC200;
const SYSREG_ELR_EL1: u16 = 0xC201;
const SYSREG_ESR_EL1: u16 = 0xC290;
const SYSREG_FAR_EL1: u16 = 0xC300;
const SYSREG_VBAR_EL1: u16 = 0xC600;
const PSTATE_NZCV: u64 = 0xF << 28;
const PSTATE_DAIF: u64 = 0xF << 6;
const PSTATE_MODE_MASK: u64 = 0xF;
const PSTATE_EL1H: u64 = 0b0101;
const PSTATE_EL1T: u64 = 0b0100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestExceptionClass {
    Synchronous,
    Irq,
    Fiq,
    SError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestFaultKind {
    InstructionAbort { fsc: u8 },
    PcAlignmentFault,
    DataAbort { fsc: u8 },
    UndefinedInstruction,
    Svc(u16),
    Hvc(u16),
    Smc(u16),
    Breakpoint(u16),
    SystemRegisterTrap,
    ExternalInterrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestPrivilegeState {
    pub current_el: u8,
    pub pstate: u64,
    /// Banked stack pointers used by the bounded EL0/EL1 AArch64 model.
    pub sp_el0: u64,
    pub sp_el1: u64,
}

impl Default for GuestPrivilegeState {
    fn default() -> Self {
        Self { current_el: 1, pstate: PSTATE_EL1H | PSTATE_DAIF, sp_el0: 0, sp_el1: 0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExceptionEntry {
    pub from_el: u8,
    pub to_el: u8,
    pub vector_address: u64,
    pub esr: u64,
    pub far: Option<u64>,
    pub class: GuestExceptionClass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceptionError {
    UnsupportedTargetEl,
    InvalidReturnMode,
}

#[derive(Debug, Default)]
pub struct GuestExceptionEngine {
    pub entries: u64,
    pub erets: u64,
}

impl GuestExceptionEngine {
    pub fn enter(
        &mut self,
        cpu: &mut CpuState,
        state: &mut GuestPrivilegeState,
        class: GuestExceptionClass,
        fault: Option<GuestFaultKind>,
        far: Option<u64>,
        access_size: u8,
        write: bool,
    ) -> Result<ExceptionEntry, ExceptionError> {
        if state.current_el > 1 {
            return Err(ExceptionError::UnsupportedTargetEl);
        }
        let from_el = state.current_el;
        let old_pstate = (state.pstate & !PSTATE_NZCV) | (u64::from(cpu.nzcv) & PSTATE_NZCV);
        // Save the active stack pointer into its bank, then switch to SP_EL1
        // before entering the EL1h vector table.
        if from_el == 0 {
            state.sp_el0 = cpu.sp;
            cpu.sp = state.sp_el1;
        } else if old_pstate & PSTATE_MODE_MASK == PSTATE_EL1T {
            state.sp_el0 = cpu.sp;
            cpu.sp = state.sp_el1;
        } else {
            state.sp_el1 = cpu.sp;
        }
        let vbar = *cpu.sysregs.get(&SYSREG_VBAR_EL1).unwrap_or(&0) & !0x7FF;
        // Keep the exception class supplied by the caller. The syndrome
        // encoder describes only synchronous exceptions; using its returned
        // class for vector selection would turn an IRQ with no fault payload
        // into a synchronous exception at the wrong VBAR slot.
        let (_, ec, iss) = encode_syndrome(fault, from_el, access_size, write);
        let esr = if class == GuestExceptionClass::Synchronous {
            ((ec as u64) << 26) | (1u64 << 25) | (iss as u64 & 0x1FF_FFFF)
        } else {
            0
        };
        cpu.sysregs.insert(SYSREG_ELR_EL1, cpu.pc);
        cpu.sysregs.insert(SYSREG_SPSR_EL1, old_pstate);
        cpu.sysregs.insert(SYSREG_ESR_EL1, esr);
        if let Some(address) = far {
            cpu.sysregs.insert(SYSREG_FAR_EL1, address);
        } else {
            cpu.sysregs.remove(&SYSREG_FAR_EL1);
        }
        let vector = vector_offset(from_el, old_pstate, class);
        let vector_address = vbar.wrapping_add(vector);
        state.pstate = (old_pstate & PSTATE_NZCV) | PSTATE_EL1H | PSTATE_DAIF;
        state.current_el = 1;
        cpu.pc = vector_address;
        cpu.halted = false;
        cpu.last_exception = match fault {
            Some(GuestFaultKind::Svc(imm)) => Some(SysException::Svc(imm)),
            Some(GuestFaultKind::Hvc(imm)) => Some(SysException::Hvc(imm)),
            Some(GuestFaultKind::Smc(imm)) => Some(SysException::Smc(imm)),
            Some(GuestFaultKind::Breakpoint(imm)) => Some(SysException::Brk(imm)),
            _ => None,
        };
        self.entries = self.entries.wrapping_add(1);
        Ok(ExceptionEntry { from_el, to_el: 1, vector_address, esr, far, class })
    }

    pub fn eret(
        &mut self,
        cpu: &mut CpuState,
        state: &mut GuestPrivilegeState,
    ) -> Result<(), ExceptionError> {
        if state.current_el != 1 {
            return Err(ExceptionError::UnsupportedTargetEl);
        }
        let spsr = *cpu.sysregs.get(&SYSREG_SPSR_EL1).unwrap_or(&0);
        let mode = spsr & PSTATE_MODE_MASK;
        let target_el = match mode {
            0b0000 => 0,
            PSTATE_EL1T | PSTATE_EL1H => 1,
            _ => return Err(ExceptionError::InvalidReturnMode),
        };
        let elr = *cpu.sysregs.get(&SYSREG_ELR_EL1).unwrap_or(&0);
        if target_el == 0 {
            state.sp_el1 = cpu.sp;
            cpu.sp = state.sp_el0;
        } else if mode == PSTATE_EL1T {
            state.sp_el1 = cpu.sp;
            cpu.sp = state.sp_el0;
        } else {
            state.sp_el1 = cpu.sp;
        }
        state.current_el = target_el;
        state.pstate = spsr;
        // CpuState::nzcv retains the architectural bit[31:28] placement.
        cpu.nzcv = (spsr & PSTATE_NZCV) as u32;
        cpu.pc = elr;
        cpu.halted = false;
        self.erets = self.erets.wrapping_add(1);
        Ok(())
    }
}

fn vector_offset(from_el: u8, old_pstate: u64, class: GuestExceptionClass) -> u64 {
    let class_offset = match class {
        GuestExceptionClass::Synchronous => 0x000,
        GuestExceptionClass::Irq => 0x080,
        GuestExceptionClass::Fiq => 0x100,
        GuestExceptionClass::SError => 0x180,
    };
    if from_el == 0 {
        // Lower EL using AArch64.
        0x400 + class_offset
    } else if old_pstate & PSTATE_MODE_MASK == PSTATE_EL1T {
        // Current EL using SP_EL0.
        class_offset
    } else {
        // Current EL using SP_EL1.
        0x200 + class_offset
    }
}

fn encode_syndrome(
    fault: Option<GuestFaultKind>,
    from_el: u8,
    access_size: u8,
    write: bool,
) -> (GuestExceptionClass, u8, u32) {
    let Some(fault) = fault else { return (GuestExceptionClass::Synchronous, 0, 0); };
    match fault {
        GuestFaultKind::InstructionAbort { fsc } => (GuestExceptionClass::Synchronous, if from_el == 0 { 0x20 } else { 0x21 }, u32::from(fsc & 0x3F)),
        GuestFaultKind::PcAlignmentFault => (GuestExceptionClass::Synchronous, 0x22, 0),
        GuestFaultKind::DataAbort { fsc } => {
            // ISV=0 means the access size/register fields are not valid. Keep
            // only WnR and DFSC, which are independently defined in the ISS;
            // do not publish SAS while ISV is clear.
            let _ = access_size;
            let iss = ((write as u32) << 6) | u32::from(fsc & 0x3F);
            (GuestExceptionClass::Synchronous, if from_el == 0 { 0x24 } else { 0x25 }, iss)
        }
        GuestFaultKind::UndefinedInstruction => (GuestExceptionClass::Synchronous, 0x00, 0),
        GuestFaultKind::Svc(imm) => (GuestExceptionClass::Synchronous, 0x15, imm as u32),
        GuestFaultKind::Hvc(imm) => (GuestExceptionClass::Synchronous, 0x16, imm as u32),
        GuestFaultKind::Smc(imm) => (GuestExceptionClass::Synchronous, 0x17, imm as u32),
        GuestFaultKind::Breakpoint(imm) => (GuestExceptionClass::Synchronous, 0x3C, imm as u32),
        GuestFaultKind::SystemRegisterTrap => (GuestExceptionClass::Synchronous, 0x18, 0),
        GuestFaultKind::ExternalInterrupt => (GuestExceptionClass::Irq, 0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_el_svc_enters_el1_sync_vector_and_saves_state() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x1234;
        cpu.nzcv = 0xA000_0000;
        cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x8000);
        let mut state = GuestPrivilegeState { current_el: 0, pstate: 0xA000_0000, sp_el0: 0, sp_el1: 0x8000 };
        let mut engine = GuestExceptionEngine::default();
        let entry = engine.enter(&mut cpu, &mut state, GuestExceptionClass::Synchronous, Some(GuestFaultKind::Svc(0x55AA)), None, 0, false).unwrap();
        assert_eq!(entry.vector_address, 0x8400);
        assert_eq!(cpu.sysregs[&SYSREG_ELR_EL1], 0x1234);
        assert_eq!(cpu.sysregs[&SYSREG_ESR_EL1] >> 26, 0x15);
        assert_eq!(cpu.sysregs[&SYSREG_ESR_EL1] & 0xFFFF, 0x55AA);
        assert_eq!(state.current_el, 1);
    }

    #[test]
    fn eret_restores_el0_pstate_and_pc() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x9000;
        cpu.sysregs.insert(SYSREG_ELR_EL1, 0x4000);
        cpu.sysregs.insert(SYSREG_SPSR_EL1, 0x6000_0000);
        let mut state = GuestPrivilegeState::default();
        let mut engine = GuestExceptionEngine::default();
        engine.eret(&mut cpu, &mut state).unwrap();
        assert_eq!(cpu.pc, 0x4000);
        assert_eq!(state.current_el, 0);
        assert_eq!(cpu.nzcv, 0x6000_0000);
    }

    #[test]
    fn current_el_spx_irq_uses_vector_offset_0x280() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x1000;
        cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x8000);
        let mut state = GuestPrivilegeState::default();
        let mut engine = GuestExceptionEngine::default();
        let entry = engine.enter(&mut cpu, &mut state, GuestExceptionClass::Irq, None, None, 0, false).unwrap();
        assert_eq!(entry.vector_address, 0x8280);
    }

    #[test]
    fn irq_fiq_and_serror_keep_their_vector_class_and_do_not_synthesize_esr() {
        for (class, offset) in [
            (GuestExceptionClass::Irq, 0x280),
            (GuestExceptionClass::Fiq, 0x300),
            (GuestExceptionClass::SError, 0x380),
        ] {
            let mut cpu = CpuState::default();
            cpu.pc = 0x1234;
            cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x8000);
            let mut state = GuestPrivilegeState::default();
            let mut engine = GuestExceptionEngine::default();
            let entry = engine.enter(&mut cpu, &mut state, class, None, None, 0, false).unwrap();
            assert_eq!(entry.class, class);
            assert_eq!(entry.vector_address, 0x8000 + offset);
            assert_eq!(cpu.pc, 0x8000 + offset);
            assert_eq!(cpu.sysregs[&SYSREG_ESR_EL1], 0);
            assert_eq!(cpu.sysregs[&SYSREG_ELR_EL1], 0x1234);
        }
    }

    #[test]
    fn lower_el_irq_uses_lower_el_irq_vector_not_sync_vector() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x4000;
        cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x8000);
        let mut state = GuestPrivilegeState { current_el: 0, pstate: 0, sp_el0: 0, sp_el1: 0x9000 };
        let mut engine = GuestExceptionEngine::default();
        let entry = engine.enter(&mut cpu, &mut state, GuestExceptionClass::Irq, None, None, 0, false).unwrap();
        assert_eq!(entry.class, GuestExceptionClass::Irq);
        assert_eq!(entry.vector_address, 0x8480);
        assert_eq!(cpu.sysregs[&SYSREG_ESR_EL1], 0);
    }

    #[test]
    fn lower_el_irq_banks_sp_and_eret_restores_both_stack_pointers() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x4000;
        cpu.sp = 0x1110; // Active SP_EL0.
        cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x8000);
        let mut state = GuestPrivilegeState {
            current_el: 0,
            pstate: 0,
            sp_el0: 0,
            sp_el1: 0x2220,
        };
        let mut engine = GuestExceptionEngine::default();

        let entry = engine.enter(&mut cpu, &mut state, GuestExceptionClass::Irq, None, None, 0, false).unwrap();
        assert_eq!(entry.vector_address, 0x8480); // Lower EL AArch64 IRQ vector.
        assert_eq!(cpu.sp, 0x2220);
        assert_eq!(state.sp_el0, 0x1110);
        assert_eq!(state.current_el, 1);

        cpu.sp = 0x3330; // Handler uses its EL1 stack.
        engine.eret(&mut cpu, &mut state).unwrap();
        assert_eq!(cpu.sp, 0x1110);
        assert_eq!(state.sp_el0, 0x1110);
        assert_eq!(state.sp_el1, 0x3330);
        assert_eq!(state.current_el, 0);
        assert_eq!(cpu.pc, 0x4000);
    }

    #[test]
    fn current_el_sp0_exception_switches_to_sp_el1_and_returns_to_sp_el0() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x5000;
        cpu.sp = 0x1110;
        cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x9000);
        let mut state = GuestPrivilegeState {
            current_el: 1,
            pstate: PSTATE_EL1T | PSTATE_DAIF,
            sp_el0: 0,
            sp_el1: 0x2220,
        };
        let mut engine = GuestExceptionEngine::default();
        let entry = engine.enter(&mut cpu, &mut state, GuestExceptionClass::Synchronous, Some(GuestFaultKind::UndefinedInstruction), None, 0, false).unwrap();
        assert_eq!(entry.vector_address, 0x9000);
        assert_eq!(cpu.sp, 0x2220);
        assert_eq!(state.sp_el0, 0x1110);

        cpu.sp = 0x3330;
        engine.eret(&mut cpu, &mut state).unwrap();
        assert_eq!(cpu.sp, 0x1110);
        assert_eq!(state.sp_el1, 0x3330);
        assert_eq!(state.current_el, 1);
        assert_eq!(state.pstate & PSTATE_MODE_MASK, PSTATE_EL1T);
    }

    #[test]
    fn pc_alignment_fault_uses_the_architectural_exception_class() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x1002;
        cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x8000);
        let mut state = GuestPrivilegeState::default();
        let mut engine = GuestExceptionEngine::default();
        let entry = engine.enter(&mut cpu, &mut state, GuestExceptionClass::Synchronous,
            Some(GuestFaultKind::PcAlignmentFault), None, 0, false).unwrap();
        assert_eq!(entry.esr >> 26, 0x22);
        assert_eq!(entry.esr & 0x1FF_FFFF, 0);
        assert_eq!(entry.vector_address, 0x8200);
    }

    #[test]
    fn data_abort_syndrome_reports_valid_fault_class_and_write_direction() {
        let mut cpu = CpuState::default();
        cpu.pc = 0xA004;
        cpu.sysregs.insert(SYSREG_VBAR_EL1, 0x8000);
        let mut state = GuestPrivilegeState::default();
        let mut engine = GuestExceptionEngine::default();
        let entry = engine.enter(
            &mut cpu,
            &mut state,
            GuestExceptionClass::Synchronous,
            Some(GuestFaultKind::DataAbort { fsc: 0x0D }),
            Some(0xDEAD_BEEF),
            8,
            true,
        ).unwrap();
        assert_eq!(entry.esr >> 26, 0x25); // Data Abort from current EL.
        assert_eq!((entry.esr >> 6) & 1, 1); // WnR.
        assert_eq!(entry.esr & 0x3F, 0x0D); // Permission fault, level 1.
        assert_eq!((entry.esr >> 22) & 0x3, 0); // ISV=0 => SAS is not asserted.
        assert_eq!(cpu.sysregs[&SYSREG_FAR_EL1], 0xDEAD_BEEF);
        assert_eq!(cpu.sysregs[&SYSREG_ELR_EL1], 0xA004);
    }

    #[test]
    fn eret_rejects_reserved_return_modes_without_mutating_cpu_state() {
        let mut cpu = CpuState::default();
        cpu.pc = 0x1234;
        cpu.sp = 0x5678;
        cpu.sysregs.insert(SYSREG_ELR_EL1, 0x9000);
        cpu.sysregs.insert(SYSREG_SPSR_EL1, 0b0010);
        let mut state = GuestPrivilegeState::default();
        let before = state;
        let mut engine = GuestExceptionEngine::default();
        assert_eq!(engine.eret(&mut cpu, &mut state), Err(ExceptionError::InvalidReturnMode));
        assert_eq!(cpu.pc, 0x1234);
        assert_eq!(cpu.sp, 0x5678);
        assert_eq!(state, before);
    }

}
