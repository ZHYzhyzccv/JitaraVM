//! Bounded PSCI conduit for the single-vCPU bring-up machine.
//!
//! The implementation advertises PSCI 1.1 and implements a single-CPU subset:
//! VERSION, FEATURES, CPU_SUSPEND (standby only), CPU_OFF, CPU_ON, AFFINITY_INFO,
//! SYSTEM_OFF and SYSTEM_RESET. Secondary CPU_ON requests are rejected because
//! this machine currently instantiates one vCPU. Power-down and reset are
//! returned to the host machine loop as explicit actions.

pub const PSCI_VERSION_FID: u32 = 0x8400_0000;
pub const PSCI_CPU_SUSPEND32_FID: u32 = 0x8400_0001;
pub const PSCI_CPU_OFF_FID: u32 = 0x8400_0002;
pub const PSCI_CPU_ON32_FID: u32 = 0x8400_0003;
pub const PSCI_AFFINITY_INFO32_FID: u32 = 0x8400_0004;
pub const PSCI_SYSTEM_OFF_FID: u32 = 0x8400_0008;
pub const PSCI_SYSTEM_RESET_FID: u32 = 0x8400_0009;
pub const PSCI_FEATURES_FID: u32 = 0x8400_000A;
pub const PSCI_CPU_SUSPEND64_FID: u32 = 0xC400_0001;
pub const PSCI_CPU_ON64_FID: u32 = 0xC400_0003;
pub const PSCI_AFFINITY_INFO64_FID: u32 = 0xC400_0004;

pub const PSCI_VERSION_1_1: u32 = 0x0001_0001;
pub const PSCI_SUCCESS: i64 = 0;
pub const PSCI_NOT_SUPPORTED: i64 = -1;
pub const PSCI_INVALID_PARAMS: i64 = -2;
pub const PSCI_ALREADY_ON: i64 = -4;
pub const PSCI_ON: i64 = 0;
pub const PSCI_OFF: i64 = 1;

const POWER_STATE_TYPE_MASK: u64 = 1 << 16;
const POWER_STATE_AFFINITY_MASK: u64 = 0b11 << 24;
const POWER_STATE_RESERVED_MASK: u64 = !((1 << 16) | (0b11 << 24) | 0xFFFF);
const MPIDR_AFFINITY_MASK: u64 = 0x0000_00FF_00FF_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsciAction {
    None,
    CpuSuspend,
    CpuOff,
    SystemOff,
    SystemReset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsciResult {
    /// PSCI return value interpreted as signed 64-bit and written to x0.
    pub value: i64,
    pub action: PsciAction,
}

impl PsciResult {
    fn result(value: i64) -> Self { Self { value, action: PsciAction::None } }
    fn action(action: PsciAction) -> Self { Self { value: PSCI_SUCCESS, action } }
}

/// Dispatch one PSCI call for a platform containing only Aff0=0 / MPIDR=0.
/// Arguments are x1..x3. CPU_ON entry points are validated but not started,
/// because no secondary vCPU object exists yet.
pub fn dispatch(function_id: u64, args: [u64; 3], current_mpidr: u64) -> PsciResult {
    let fid = function_id as u32;
    match fid {
        PSCI_VERSION_FID => PsciResult::result(PSCI_VERSION_1_1 as i64),
        PSCI_FEATURES_FID => {
            let queried = args[0] as u32;
            if supported_function(queried) {
                PsciResult::result(PSCI_SUCCESS)
            } else {
                PsciResult::result(PSCI_NOT_SUPPORTED)
            }
        }
        PSCI_CPU_SUSPEND32_FID | PSCI_CPU_SUSPEND64_FID => {
            let power_state = if fid == PSCI_CPU_SUSPEND32_FID { u64::from(args[0] as u32) } else { args[0] };
            // Only shallow standby is modeled. Powerdown and deeper affinity
            // states would require additional CPU lifecycle/retention logic.
            let invalid = power_state & POWER_STATE_RESERVED_MASK != 0
                || power_state & 0xFFFF != 0 // Only the platform's state-id 0 standby state exists.
                || power_state & POWER_STATE_TYPE_MASK != 0
                || power_state & POWER_STATE_AFFINITY_MASK != 0;
            if invalid { PsciResult::result(PSCI_INVALID_PARAMS) }
            else { PsciResult::action(PsciAction::CpuSuspend) }
        }
        PSCI_CPU_OFF_FID => PsciResult::action(PsciAction::CpuOff),
        PSCI_CPU_ON32_FID | PSCI_CPU_ON64_FID => {
            let is_32bit = fid == PSCI_CPU_ON32_FID;
            let target_mpidr = if is_32bit { u64::from(args[0] as u32) } else { args[0] };
            let entry_point = if is_32bit { u64::from(args[1] as u32) } else { args[1] };
            if !valid_mpidr(target_mpidr) {
                PsciResult::result(PSCI_INVALID_PARAMS)
            } else if target_mpidr == current_mpidr {
                // PSCI reports ALREADY_ON for an online target CPU; the entry
                // point is not consumed for a CPU that is already running.
                PsciResult::result(PSCI_ALREADY_ON)
            } else if entry_point == 0 || (entry_point & 3) != 0 {
                PsciResult::result(PSCI_INVALID_PARAMS)
            } else {
                // The CPU is not present in this single-vCPU platform.
                PsciResult::result(PSCI_INVALID_PARAMS)
            }
        }
        PSCI_AFFINITY_INFO32_FID | PSCI_AFFINITY_INFO64_FID => {
            let is_32bit = fid == PSCI_AFFINITY_INFO32_FID;
            let target_mpidr = if is_32bit { u64::from(args[0] as u32) } else { args[0] };
            let lowest_affinity_level = if is_32bit { u64::from(args[1] as u32) } else { args[1] };
            if !valid_mpidr(target_mpidr) || !valid_mpidr(current_mpidr)
                || target_mpidr != current_mpidr || lowest_affinity_level != 0 {
                PsciResult::result(PSCI_INVALID_PARAMS)
            } else {
                PsciResult::result(PSCI_ON)
            }
        }
        PSCI_SYSTEM_OFF_FID => PsciResult::action(PsciAction::SystemOff),
        PSCI_SYSTEM_RESET_FID => PsciResult::action(PsciAction::SystemReset),
        _ => PsciResult::result(PSCI_NOT_SUPPORTED),
    }
}

fn valid_mpidr(mpidr: u64) -> bool {
    // MPIDR affinity fields are Aff0[7:0], Aff1[15:8], Aff2[23:16],
    // and Aff3[39:32]. Bits 31:24 and 63:40 are reserved in this model.
    mpidr & !MPIDR_AFFINITY_MASK == 0
}

fn supported_function(fid: u32) -> bool {
    matches!(fid,
        PSCI_VERSION_FID
        | PSCI_CPU_SUSPEND32_FID | PSCI_CPU_SUSPEND64_FID
        | PSCI_CPU_OFF_FID
        | PSCI_CPU_ON32_FID | PSCI_CPU_ON64_FID
        | PSCI_AFFINITY_INFO32_FID | PSCI_AFFINITY_INFO64_FID
        | PSCI_SYSTEM_OFF_FID | PSCI_SYSTEM_RESET_FID
        | PSCI_FEATURES_FID
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_psci_version_and_feature_discovery() {
        assert_eq!(dispatch(PSCI_VERSION_FID as u64, [0; 3], 0), PsciResult::result(PSCI_VERSION_1_1 as i64));
        assert_eq!(dispatch(PSCI_FEATURES_FID as u64, [PSCI_CPU_ON64_FID as u64, 0, 0], 0).value, 0);
        assert_eq!(dispatch(PSCI_FEATURES_FID as u64, [0xC400_00FF, 0, 0], 0).value, PSCI_NOT_SUPPORTED);
    }

    #[test]
    fn cpu_suspend_only_accepts_standby_on_the_single_affinity_level() {
        assert_eq!(dispatch(PSCI_CPU_SUSPEND64_FID as u64, [0, 0, 0], 0).action, PsciAction::CpuSuspend);
        assert_eq!(dispatch(PSCI_CPU_SUSPEND64_FID as u64, [1 << 16, 0, 0], 0).value, PSCI_INVALID_PARAMS);
        assert_eq!(dispatch(PSCI_CPU_SUSPEND64_FID as u64, [1 << 24, 0, 0], 0).value, PSCI_INVALID_PARAMS);
        assert_eq!(dispatch(PSCI_CPU_SUSPEND64_FID as u64, [1, 0, 0], 0).value, PSCI_INVALID_PARAMS);
    }

    #[test]
    fn cpu_suspend32_uses_only_the_low_32_bit_power_state_argument() {
        // SMC32 arguments are consumed as 32-bit values. High bits in the
        // host test container must not change the architectural request.
        assert_eq!(
            dispatch(PSCI_CPU_SUSPEND32_FID as u64, [0x1_0000_0000, 0, 0], 0).action,
            PsciAction::CpuSuspend
        );
        assert_eq!(
            dispatch(PSCI_CPU_SUSPEND64_FID as u64, [0x1_0000_0000, 0, 0], 0).value,
            PSCI_INVALID_PARAMS
        );
    }

    #[test]
    fn cpu_hotplug_and_affinity_results_match_single_cpu_topology() {
        assert_eq!(dispatch(PSCI_CPU_ON64_FID as u64, [0, 0x8000, 0], 0).value, PSCI_ALREADY_ON);
        assert_eq!(dispatch(PSCI_CPU_ON64_FID as u64, [0, 0, 0], 0).value, PSCI_ALREADY_ON);
        assert_eq!(dispatch(PSCI_CPU_ON64_FID as u64, [1, 0x8000, 0], 0).value, PSCI_INVALID_PARAMS);
        assert_eq!(dispatch(PSCI_CPU_ON64_FID as u64, [1 << 24, 0x8000, 0], 0).value, PSCI_INVALID_PARAMS);
        // SMC32 consumes the low 32 bits of MPIDR and entry point arguments.
        assert_eq!(dispatch(PSCI_CPU_ON32_FID as u64, [0x1_0000_0000, 0x1_0000_8000, 0], 0).value, PSCI_ALREADY_ON);
        assert_eq!(dispatch(PSCI_AFFINITY_INFO64_FID as u64, [0, 0, 0], 0).value, PSCI_ON);
        assert_eq!(dispatch(PSCI_AFFINITY_INFO64_FID as u64, [1, 0, 0], 0).value, PSCI_INVALID_PARAMS);
        assert_eq!(dispatch(PSCI_AFFINITY_INFO64_FID as u64, [1 << 24, 0, 0], 0).value, PSCI_INVALID_PARAMS);
    }

    #[test]
    fn power_management_calls_return_explicit_machine_actions() {
        assert_eq!(dispatch(PSCI_CPU_OFF_FID as u64, [0; 3], 0).action, PsciAction::CpuOff);
        assert_eq!(dispatch(PSCI_SYSTEM_OFF_FID as u64, [0; 3], 0).action, PsciAction::SystemOff);
        assert_eq!(dispatch(PSCI_SYSTEM_RESET_FID as u64, [0; 3], 0).action, PsciAction::SystemReset);
    }
}
