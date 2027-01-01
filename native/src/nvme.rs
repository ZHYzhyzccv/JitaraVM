//! Bounded NVMe controller model for JitaraVM.
//!
//! The controller now runs behind the software Guest ECAM/BAR bus and uses the
//! same fixed GuestRam allocation exposed to the machine physical bus. NVMe PRP
//! DMA resolves guest-physical addresses into RAM only; this is not Guest VA
//! translation or an IOMMU. The supported controller subset remains bounded:
//! one namespace, one I/O queue pair, contiguous queues, one PRP list page,
//! Identify, queue management, READ/WRITE/FLUSH, and polling completions.

use crate::block_device::{BlockDevice, BlockError, BlockGeometry};
use std::collections::HashMap;
use std::sync::Arc;

pub const BAR0_CAP: u64 = 0x0000;
pub const BAR0_VS: u64 = 0x0008;
pub const BAR0_INTMS: u64 = 0x000C;
pub const BAR0_INTMC: u64 = 0x0010;
pub const BAR0_CC: u64 = 0x0014;
pub const BAR0_CSTS: u64 = 0x001C;
pub const BAR0_AQA: u64 = 0x0024;
pub const BAR0_ASQ: u64 = 0x0028;
pub const BAR0_ACQ: u64 = 0x0030;
pub const BAR0_DOORBELL: u64 = 0x1000;

const PAGE_SIZE: u64 = 4096;
const SQ_ENTRY_SIZE: usize = 64;
const CQ_ENTRY_SIZE: usize = 16;
const MAX_QUEUE_ENTRIES: u16 = 64;
const MAX_IO_QUEUES: u16 = 1;
const MAX_TRANSFER_BYTES: usize = 1024 * 1024;
const MAX_PRP_LIST_ENTRIES: usize = (PAGE_SIZE as usize) / 8;

const CC_EN: u32 = 1;
const CC_MPS_MASK: u32 = 0xF << 7;
const CC_IOSQES_MASK: u32 = 0xF << 16;
const CC_IOCQES_MASK: u32 = 0xF << 20;
const CSTS_RDY: u32 = 1;
const CSTS_CFS: u32 = 1 << 1;
const CSTS_SHST_MASK: u32 = 0x3 << 2;
const CSTS_SHST_PROCESSING: u32 = 0x1 << 2;
const CSTS_SHST_COMPLETE: u32 = 0x2 << 2;

const CC_SHN_MASK: u32 = 0x3 << 14;
const CC_AMS_MASK: u32 = 0x7 << 11;
const CC_RESERVED_MASK: u32 = 0xFF00_000E | (1 << 24);

const ADMIN_DELETE_IO_SQ: u8 = 0x00;
const ADMIN_CREATE_IO_SQ: u8 = 0x01;
const ADMIN_DELETE_IO_CQ: u8 = 0x04;
const ADMIN_CREATE_IO_CQ: u8 = 0x05;
const ADMIN_IDENTIFY: u8 = 0x06;
const ADMIN_GET_LOG_PAGE: u8 = 0x02;
const ADMIN_SET_FEATURES: u8 = 0x09;
const ADMIN_GET_FEATURES: u8 = 0x0A;
const FEATURE_VOLATILE_WRITE_CACHE: u8 = 0x06;
const FEATURE_NUMBER_OF_QUEUES: u8 = 0x07;

const NVM_FLUSH: u8 = 0x00;
const NVM_WRITE: u8 = 0x01;
const NVM_READ: u8 = 0x02;
const NVM_FUA: u32 = 1 << 30;

// Completion Status Field: SCT in bits 11:9, SC in bits 8:1, phase in bit 0.
const SCT_GENERIC: u16 = 0;
const SCT_COMMAND_SPECIFIC: u16 = 1;
const SCT_MEDIA: u16 = 2;
const SC_SUCCESS: u16 = 0x00;
const SC_COMPLETION_QUEUE_INVALID: u16 = 0x00;
const SC_INVALID_QUEUE_ID: u16 = 0x01;
const SC_INVALID_QUEUE_SIZE: u16 = 0x02;
const SC_INVALID_INTERRUPT_VECTOR: u16 = 0x08;
const SC_COMMAND_SEQUENCE_ERROR: u16 = 0x0C;
const SC_INVALID_QUEUE_DELETION: u16 = 0x0C;
const SC_INVALID_OPCODE: u16 = 0x01;
const SC_INVALID_FIELD: u16 = 0x02;
const SC_DATA_TRANSFER: u16 = 0x04;
const SC_INTERNAL: u16 = 0x06;
const SC_INVALID_NAMESPACE: u16 = 0x0B;
const SC_LBA_RANGE: u16 = 0x80;
const SC_WRITE_FAULT: u16 = 0x80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestMemoryError {
    OutOfRange,
    AddressOverflow,
}

/// Guest-physical memory access contract. The implementation must validate the
/// whole range and must not expose host pointers to the emulated controller.
pub trait GuestPhysicalMemory: Send + Sync {
    /// Validate that an entire guest-physical byte range is backed by RAM and
    /// is legal for DMA. Implementations must reject overflow and MMIO holes.
    /// The mapping must remain stable for the immediately following transfer.
    fn validate_range(&self, guest_physical_address: u64, length: usize) -> Result<(), GuestMemoryError>;
    fn read(&self, guest_physical_address: u64, output: &mut [u8]) -> Result<(), GuestMemoryError>;
    fn write(&self, guest_physical_address: u64, input: &[u8]) -> Result<(), GuestMemoryError>;
}

/// Optional interrupt hook. A future GIC/MSI-X integration can implement this;
/// for now the controller remains usable in polling mode when no sink is set.
pub trait NvmeInterruptSink: Send + Sync {
    fn raise(&self, vector: u16);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvmeError {
    InvalidAccessWidth,
    UnalignedRegister,
    InvalidRegister,
    ControllerDisabled,
    ControllerEnabled,
    InvalidConfiguration,
    InvalidQueue,
    GuestMemory,
    CompletionQueueFull,
    BackendFailure,
}

#[derive(Debug, Clone, Copy)]
struct SubmissionQueue {
    base: u64,
    entries: u16,
    head: u16,
    tail: u16,
}

#[derive(Debug, Clone, Copy)]
struct CompletionQueue {
    base: u64,
    entries: u16,
    head: u16,
    tail: u16,
    phase: bool,
    interrupt_enabled: bool,
    interrupt_vector: u16,
}

#[derive(Debug, Clone, Copy)]
struct CompletionResult {
    dw0: u32,
    dw1: u32,
    sct: u16,
    sc: u16,
}

impl CompletionResult {
    fn success(dw0: u32) -> Self {
        Self { dw0, dw1: 0, sct: SCT_GENERIC, sc: SC_SUCCESS }
    }

    fn error(sct: u16, sc: u16) -> Self {
        Self { dw0: 0, dw1: 0, sct, sc }
    }

    fn generic(sc: u16) -> Self {
        Self::error(SCT_GENERIC, sc)
    }

    fn status_word(self, phase: bool) -> u16 {
        let phase_bit = if phase { 1u16 } else { 0u16 };
        ((self.sct & 0x7) << 9) | ((self.sc & 0xFF) << 1) | phase_bit
    }
}

/// A bounded software NVMe controller connected to the common BlockDevice
/// contract.  It intentionally advertises one 4 KiB memory page size and one
/// I/O queue pair until Guest DMA and interrupt infrastructure are complete.
pub struct NvmeController {
    memory: Arc<dyn GuestPhysicalMemory>,
    backend: Arc<dyn BlockDevice>,
    interrupt_sink: Option<Arc<dyn NvmeInterruptSink>>,
    cap: u64,
    version: u32,
    int_mask: u32,
    cc: u32,
    csts: u32,
    aqa: u32,
    asq: u64,
    acq: u64,
    enabled: bool,
    admin_sq: Option<SubmissionQueue>,
    admin_cq: Option<CompletionQueue>,
    io_sqs: HashMap<u16, SubmissionQueue>,
    io_cqs: HashMap<u16, CompletionQueue>,
}

impl NvmeController {
    pub fn new(
        memory: Arc<dyn GuestPhysicalMemory>,
        backend: Arc<dyn BlockDevice>,
        interrupt_sink: Option<Arc<dyn NvmeInterruptSink>>,
    ) -> Self {
        // MQES=63 (64 entries), CQR=1, TO=1, CSS.NVM=1, MPSMIN=MPSMAX=0,
        // DSTRD=0. CQR=1 matches this implementation's contiguous queue model.
        let cap = 63u64 | (1 << 16) | (1 << 24) | (1 << 37);
        Self {
            memory,
            backend,
            interrupt_sink,
            cap,
            version: 0x0002_0000,
            int_mask: 0,
            cc: 0,
            csts: 0,
            aqa: 0,
            asq: 0,
            acq: 0,
            enabled: false,
            admin_sq: None,
            admin_cq: None,
            io_sqs: HashMap::new(),
            io_cqs: HashMap::new(),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.enabled
            && (self.csts & CSTS_RDY) != 0
            && (self.csts & CSTS_CFS) == 0
            && (self.csts & CSTS_SHST_MASK) == 0
    }

    pub fn read_mmio(&self, offset: u64, width: u8) -> Result<u64, NvmeError> {
        if offset & 3 != 0 {
            return Err(NvmeError::UnalignedRegister);
        }
        match (offset, width) {
            (BAR0_CAP, 8) => Ok(self.cap),
            (BAR0_VS, 4) => Ok(self.version as u64),
            (BAR0_INTMS, 4) => Ok(self.int_mask as u64),
            (BAR0_INTMC, 4) => Ok(self.int_mask as u64),
            (BAR0_CC, 4) => Ok(self.cc as u64),
            (BAR0_CSTS, 4) => Ok(self.csts as u64),
            (BAR0_AQA, 4) => Ok(self.aqa as u64),
            (BAR0_ASQ, 8) => Ok(self.asq),
            (BAR0_ACQ, 8) => Ok(self.acq),
            // Reserved and unimplemented optional controller registers are
            // read-only zero in this bounded model.
            (0x0018 | 0x0020, 4) => Ok(0),
            (offset, 4) if (0x0038..BAR0_DOORBELL).contains(&offset) => Ok(0),
            (offset, 4) if offset >= BAR0_DOORBELL => self.read_doorbell(offset),
            (_, 2 | 8) => Err(NvmeError::InvalidRegister),
            _ => Err(NvmeError::InvalidAccessWidth),
        }
    }

    pub fn write_mmio(&mut self, offset: u64, width: u8, value: u64) -> Result<(), NvmeError> {
        if width == 4 && value > u32::MAX as u64 {
            return Err(NvmeError::InvalidAccessWidth);
        }
        match (offset, width) {
            (BAR0_INTMS, 4) => {
                self.int_mask |= value as u32;
                Ok(())
            }
            (BAR0_INTMC, 4) => {
                self.int_mask &= !(value as u32);
                Ok(())
            }
            (BAR0_AQA, 4) if !self.enabled => {
                self.aqa = value as u32;
                Ok(())
            }
            (BAR0_ASQ, 8) if !self.enabled => {
                self.asq = value;
                Ok(())
            }
            (BAR0_ACQ, 8) if !self.enabled => {
                self.acq = value;
                Ok(())
            }
            (BAR0_CC, 4) => self.write_cc(value as u32),
            (offset, 4) if offset >= BAR0_DOORBELL => self.write_doorbell(offset, value as u32),
            (BAR0_AQA | BAR0_ASQ | BAR0_ACQ, _) if self.enabled => Err(NvmeError::ControllerEnabled),
            (BAR0_CAP | BAR0_VS | BAR0_CSTS, _) => Err(NvmeError::InvalidRegister),
            (offset, _) if offset & 3 != 0 => Err(NvmeError::UnalignedRegister),
            (_, 2 | 8) => Err(NvmeError::InvalidRegister),
            _ => Err(NvmeError::InvalidAccessWidth),
        }
    }

    fn write_cc(&mut self, value: u32) -> Result<(), NvmeError> {
        let was_enabled = self.enabled;
        let wants_enabled = (value & CC_EN) != 0;
        let shn = (value & CC_SHN_MASK) >> 14;

        // The only CC field accepted while enabled is SHN. Configuration fields
        // are immutable until the controller is disabled and reset.
        if was_enabled && wants_enabled {
            if (value & !CC_SHN_MASK) != (self.cc & !CC_SHN_MASK) {
                return Err(NvmeError::ControllerEnabled);
            }
            // Once shutdown processing starts, only an identical SHN write is
            // accepted. In particular, software cannot cancel an in-progress
            // shutdown by clearing SHN while EN remains set.
            if (self.csts & CSTS_SHST_MASK) != 0 {
                return if (self.cc & CC_SHN_MASK) == (value & CC_SHN_MASK) {
                    Ok(())
                } else {
                    Err(NvmeError::ControllerEnabled)
                };
            }
            if shn == 0 {
                self.cc = value;
                return Ok(());
            }
            if shn == 3 {
                return Err(NvmeError::InvalidConfiguration);
            }

            self.cc = value;
            self.csts = (self.csts & !CSTS_SHST_MASK) | CSTS_SHST_PROCESSING;
            self.maybe_finish_shutdown()?;
            return Ok(());
        }

        // Whenever EN is clear (or is being cleared), SHN must be zero in
        // that same CC write. A completed shutdown cannot be restarted by
        // merely clearing SHN while EN remains set; it requires a reset.
        if shn != 0 || (value & CC_RESERVED_MASK) != 0 || (value & CC_AMS_MASK) != 0 {
            if wants_enabled {
                self.csts |= CSTS_CFS;
            }
            return Err(NvmeError::InvalidConfiguration);
        }
        self.cc = value & !CC_SHN_MASK;

        if !wants_enabled {
            self.enabled = false;
            self.csts &= !(CSTS_RDY | CSTS_CFS | CSTS_SHST_MASK);
            self.admin_sq = None;
            self.admin_cq = None;
            self.io_sqs.clear();
            self.io_cqs.clear();
            return Ok(());
        }

        let iosqes = (value & CC_IOSQES_MASK) >> 16;
        let iocqes = (value & CC_IOCQES_MASK) >> 20;
        let mps = (value & CC_MPS_MASK) >> 7;
        let css = (value >> 4) & 0x7;
        let asq_entries = ((self.aqa & 0xFFF) + 1) as u16;
        let acq_entries = (((self.aqa >> 16) & 0xFFF) + 1) as u16;
        let valid = iosqes == 6
            && iocqes == 4
            && mps == 0
            && css == 0
            && (2..=MAX_QUEUE_ENTRIES).contains(&asq_entries)
            && (2..=MAX_QUEUE_ENTRIES).contains(&acq_entries)
            && (self.aqa & 0xF000_F000) == 0
            && self.asq != 0
            && self.acq != 0
            && self.asq % PAGE_SIZE == 0
            && self.acq % PAGE_SIZE == 0
            && !ranges_overlap(
                self.asq,
                u64::from(asq_entries) * SQ_ENTRY_SIZE as u64,
                self.acq,
                u64::from(acq_entries) * CQ_ENTRY_SIZE as u64,
            );
        if !valid {
            self.csts |= CSTS_CFS;
            return Err(NvmeError::InvalidConfiguration);
        }
        let admin_sq_bytes = usize::from(asq_entries) * SQ_ENTRY_SIZE;
        let admin_cq_bytes = usize::from(acq_entries) * CQ_ENTRY_SIZE;
        if self.memory.validate_range(self.asq, admin_sq_bytes).is_err()
            || self.memory.validate_range(self.acq, admin_cq_bytes).is_err()
        {
            self.csts |= CSTS_CFS;
            return Err(NvmeError::GuestMemory);
        }

        self.admin_sq = Some(SubmissionQueue { base: self.asq, entries: asq_entries, head: 0, tail: 0 });
        self.admin_cq = Some(CompletionQueue {
            base: self.acq,
            entries: acq_entries,
            head: 0,
            tail: 0,
            phase: true,
            interrupt_enabled: self.interrupt_sink.is_some(),
            interrupt_vector: 0,
        });
        self.io_sqs.clear();
        self.io_cqs.clear();
        self.csts &= !(CSTS_CFS | CSTS_SHST_MASK);
        self.csts |= CSTS_RDY;
        self.enabled = true;
        Ok(())
    }

    fn submission_queues_drained(&self) -> bool {
        let admin_drained = self.admin_sq.map(|queue| queue.head == queue.tail).unwrap_or(true);
        admin_drained && self.io_sqs.values().all(|queue| queue.head == queue.tail)
    }

    fn maybe_finish_shutdown(&mut self) -> Result<(), NvmeError> {
        if (self.csts & CSTS_SHST_MASK) != CSTS_SHST_PROCESSING || !self.submission_queues_drained() {
            return Ok(());
        }
        let shutdown_notification = (self.cc & CC_SHN_MASK) >> 14;
        // SHN=01 requests a normal shutdown and must persist completed writes;
        // SHN=10 is abrupt and intentionally does not promise a final flush.
        if shutdown_notification == 1 && self.backend.flush().is_err() {
            self.csts |= CSTS_CFS;
            return Err(NvmeError::BackendFailure);
        }
        self.csts = (self.csts & !CSTS_SHST_MASK) | CSTS_SHST_COMPLETE;
        Ok(())
    }

    fn read_doorbell(&self, offset: u64) -> Result<u64, NvmeError> {
        let relative = offset.checked_sub(BAR0_DOORBELL).ok_or(NvmeError::InvalidRegister)?;
        if relative & 3 != 0 {
            return Err(NvmeError::UnalignedRegister);
        }
        let index = relative / 4;
        let qid = u16::try_from(index / 2).map_err(|_| NvmeError::InvalidQueue)?;
        if qid > MAX_IO_QUEUES { return Err(NvmeError::InvalidQueue); }
        if index & 1 == 0 {
            self.sq_snapshot(qid).map(|q| q.3 as u64).ok_or(NvmeError::InvalidQueue)
        } else {
            self.cq_snapshot(qid).map(|q| q.2 as u64).ok_or(NvmeError::InvalidQueue)
        }
    }

    fn write_doorbell(&mut self, offset: u64, value: u32) -> Result<(), NvmeError> {
        let shst = self.csts & CSTS_SHST_MASK;
        let controller_operational = self.enabled
            && (self.csts & CSTS_RDY) != 0
            && (self.csts & CSTS_CFS) == 0
            && (shst == 0 || shst == CSTS_SHST_PROCESSING);
        if !controller_operational {
            return Err(NvmeError::ControllerDisabled);
        }
        let relative = offset.checked_sub(BAR0_DOORBELL).ok_or(NvmeError::InvalidRegister)?;
        if relative & 3 != 0 {
            return Err(NvmeError::UnalignedRegister);
        }
        let index = relative / 4;
        let qid = u16::try_from(index / 2).map_err(|_| NvmeError::InvalidQueue)?;
        if qid > MAX_IO_QUEUES { return Err(NvmeError::InvalidQueue); }
        if value > u16::MAX as u32 { return Err(NvmeError::InvalidQueue); }
        let doorbell_value = value as u16;
        if index & 1 == 0 {
            // Do not accept new submissions once shutdown processing has begun.
            if shst != 0 { return Err(NvmeError::ControllerEnabled); }
            let sq = self.sq_snapshot(qid).ok_or(NvmeError::InvalidQueue)?;
            if doorbell_value >= sq.1 {
                self.csts |= CSTS_CFS;
                return Err(NvmeError::InvalidQueue);
            }
            self.set_sq_tail(qid, doorbell_value)?;
            self.process_submission_queue(qid)?;
        } else {
            let cq = self.cq_snapshot(qid).ok_or(NvmeError::InvalidQueue)?;
            if doorbell_value >= cq.1 {
                self.csts |= CSTS_CFS;
                return Err(NvmeError::InvalidQueue);
            }
            self.set_cq_head(qid, doorbell_value)?;
            self.process_submission_queue(qid)?;
            self.maybe_finish_shutdown()?;
        }
        Ok(())
    }

    fn sq_snapshot(&self, qid: u16) -> Option<(u64, u16, u16, u16)> {
        let q = if qid == 0 { self.admin_sq.as_ref() } else { self.io_sqs.get(&qid) }?;
        Some((q.base, q.entries, q.head, q.tail))
    }

    fn cq_snapshot(&self, qid: u16) -> Option<(u64, u16, u16, u16, bool, bool, u16)> {
        let q = if qid == 0 { self.admin_cq.as_ref() } else { self.io_cqs.get(&qid) }?;
        Some((q.base, q.entries, q.head, q.tail, q.phase, q.interrupt_enabled, q.interrupt_vector))
    }

    fn set_sq_tail(&mut self, qid: u16, tail: u16) -> Result<(), NvmeError> {
        let queue = if qid == 0 { self.admin_sq.as_mut() } else { self.io_sqs.get_mut(&qid) }
            .ok_or(NvmeError::InvalidQueue)?;
        queue.tail = tail;
        Ok(())
    }

    fn set_sq_head(&mut self, qid: u16, head: u16) -> Result<(), NvmeError> {
        let queue = if qid == 0 { self.admin_sq.as_mut() } else { self.io_sqs.get_mut(&qid) }
            .ok_or(NvmeError::InvalidQueue)?;
        queue.head = head;
        Ok(())
    }

    fn set_cq_head(&mut self, qid: u16, head: u16) -> Result<(), NvmeError> {
        let queue = if qid == 0 { self.admin_cq.as_mut() } else { self.io_cqs.get_mut(&qid) }
            .ok_or(NvmeError::InvalidQueue)?;
        queue.head = head;
        Ok(())
    }

    fn process_submission_queue(&mut self, qid: u16) -> Result<usize, NvmeError> {
        let mut processed = 0usize;
        loop {
            let (sq_base, sq_entries, sq_head, sq_tail) = self.sq_snapshot(qid).ok_or(NvmeError::InvalidQueue)?;
            if sq_head == sq_tail {
                break;
            }
            let (_, cq_entries, cq_head, cq_tail, _, _, _) = self.cq_snapshot(qid).ok_or(NvmeError::InvalidQueue)?;
            let next_cq_tail = (cq_tail + 1) % cq_entries;
            if next_cq_tail == cq_head {
                // Leave the SQ entry pending until the guest advances CQ head.
                break;
            }

            let command_address = sq_base
                .checked_add(u64::from(sq_head) * SQ_ENTRY_SIZE as u64)
                .ok_or(NvmeError::GuestMemory)?;
            let mut command = [0u8; SQ_ENTRY_SIZE];
            if self.memory.read(command_address, &mut command).is_err() {
                self.csts |= CSTS_CFS;
                return Err(NvmeError::GuestMemory);
            }
            let cid = read_u16(&command, 2);
            let completion = if command[1] != 0 {
                // DW0 bits 15:8 contain FUSE, reserved bits and PSDT. This
                // model supports neither fused commands nor SGL data pointers.
                CompletionResult::generic(SC_INVALID_FIELD)
            } else if qid == 0 {
                self.execute_admin(&command)
            } else {
                self.execute_io(&command)
            };
            let next_sq_head = (sq_head + 1) % sq_entries;
            self.post_completion(qid, next_sq_head, cid, completion)?;
            self.set_sq_head(qid, next_sq_head)?;
            processed += 1;
        }
        Ok(processed)
    }

    fn post_completion(
        &mut self,
        qid: u16,
        consumed_sq_head: u16,
        cid: u16,
        completion: CompletionResult,
    ) -> Result<(), NvmeError> {
        let (base, entries, head, tail, phase, interrupt_enabled, vector) =
            self.cq_snapshot(qid).ok_or(NvmeError::InvalidQueue)?;
        let next_tail = (tail + 1) % entries;
        if next_tail == head {
            return Err(NvmeError::CompletionQueueFull);
        }
        let address = base
            .checked_add(u64::from(tail) * CQ_ENTRY_SIZE as u64)
            .ok_or(NvmeError::GuestMemory)?;
        let mut entry = [0u8; CQ_ENTRY_SIZE];
        write_u32(&mut entry, 0, completion.dw0);
        write_u32(&mut entry, 4, completion.dw1);
        write_u16(&mut entry, 8, consumed_sq_head);
        write_u16(&mut entry, 10, qid);
        write_u16(&mut entry, 12, cid);
        write_u16(&mut entry, 14, completion.status_word(phase));
        if self.memory.write(address, &entry).is_err() {
            self.csts |= CSTS_CFS;
            return Err(NvmeError::GuestMemory);
        }

        let queue = if qid == 0 { self.admin_cq.as_mut() } else { self.io_cqs.get_mut(&qid) }
            .ok_or(NvmeError::InvalidQueue)?;
        queue.tail = next_tail;
        if next_tail == 0 {
            queue.phase = !queue.phase;
        }
        if interrupt_enabled && (self.int_mask & (1u32.checked_shl(vector as u32).unwrap_or(0))) == 0 {
            if let Some(sink) = &self.interrupt_sink {
                sink.raise(vector);
            }
        }
        Ok(())
    }

    fn execute_admin(&mut self, command: &[u8; SQ_ENTRY_SIZE]) -> CompletionResult {
        let opcode = command[0];
        let nsid = read_u32(command, 4);
        let prp1 = read_u64(command, 24);
        let prp2 = read_u64(command, 32);
        let cdw10 = read_u32(command, 40);
        let cdw11 = read_u32(command, 44);

        match opcode {
            ADMIN_IDENTIFY => {
                let cns = (cdw10 & 0xFF) as u8;
                if nsid > 1 || read_u64(command, 16) != 0 || read_u32(command, 44) != 0
                    || !bytes_zero(command, 48, 64)
                    || cdw10 != u32::from(cns)
                {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                let mut data = vec![0u8; PAGE_SIZE as usize];
                let result = match cns {
                    0 if nsid == 1 => self.fill_namespace_identify(&mut data),
                    1 if nsid == 0 => self.fill_controller_identify(&mut data),
                    2 if nsid <= 1 => self.fill_active_namespace_list(nsid, &mut data),
                    _ => return CompletionResult::generic(SC_INVALID_FIELD),
                };
                if result.is_err() || self.write_prp_payload(prp1, prp2, &data).is_err() {
                    CompletionResult::generic(SC_DATA_TRANSFER)
                } else {
                    CompletionResult::success(0)
                }
            }
            ADMIN_GET_LOG_PAGE => self.get_log_page(command),
            ADMIN_SET_FEATURES | ADMIN_GET_FEATURES => {
                if nsid != 0 || read_u64(command, 16) != 0 || prp1 != 0 || prp2 != 0
                    || (cdw10 & !0xFF) != 0 || !bytes_zero(command, 48, 64)
                {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                if opcode == ADMIN_SET_FEATURES {
                    self.set_feature((cdw10 & 0xFF) as u8, cdw11)
                } else {
                    if cdw11 != 0 { return CompletionResult::generic(SC_INVALID_FIELD); }
                    self.get_feature((cdw10 & 0xFF) as u8)
                }
            }
            ADMIN_CREATE_IO_CQ => {
                if nsid != 0 || read_u64(command, 16) != 0 || prp2 != 0 || !bytes_zero(command, 48, 64) {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                self.create_io_cq(prp1, cdw10, cdw11)
            }
            ADMIN_CREATE_IO_SQ => {
                if nsid != 0 || read_u64(command, 16) != 0 || prp2 != 0 || !bytes_zero(command, 52, 64) {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                self.create_io_sq(prp1, cdw10, cdw11, read_u32(command, 48))
            }
            ADMIN_DELETE_IO_SQ | ADMIN_DELETE_IO_CQ => {
                if nsid != 0 || read_u64(command, 16) != 0 || prp1 != 0 || prp2 != 0
                    || (cdw10 & 0xFFFF_0000) != 0 || !bytes_zero(command, 44, 64)
                {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                if opcode == ADMIN_DELETE_IO_SQ {
                    self.delete_io_sq((cdw10 & 0xFFFF) as u16)
                } else {
                    self.delete_io_cq((cdw10 & 0xFFFF) as u16)
                }
            }
            _ => CompletionResult::generic(SC_INVALID_OPCODE),
        }
    }

    fn set_feature(&mut self, feature: u8, value: u32) -> CompletionResult {
        match feature {
            FEATURE_NUMBER_OF_QUEUES => {
                // NVMe requires this feature to be set before creating any I/O
                // queues. Report the dedicated Command Sequence Error otherwise.
                if !self.io_sqs.is_empty() || !self.io_cqs.is_empty() {
                    return CompletionResult::generic(SC_COMMAND_SEQUENCE_ERROR);
                }
                let requested_sq = value & 0xFFFF;
                let requested_cq = value >> 16;
                // 0xFFFF encodes a request for 65,536 queues and is reserved.
                if requested_sq == 0xFFFF || requested_cq == 0xFFFF {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                // This controller allocates one SQ and one CQ. The fields are
                // zero-based, so one allocated queue in each direction is 0/0.
                // Requests may be larger; DW0 reports the actual allocation.
                CompletionResult::success(0)
            }
            FEATURE_VOLATILE_WRITE_CACHE => {
                // VWC=0 in Identify Controller: no volatile cache is present,
                // so this optional feature is not supported at all.
                CompletionResult::generic(SC_INVALID_FIELD)
            }
            0x02 if value == 0 => CompletionResult::success(0), // no-op power state
            _ => CompletionResult::generic(SC_INVALID_FIELD),
        }
    }

    fn get_feature(&self, feature: u8) -> CompletionResult {
        match feature {
            FEATURE_NUMBER_OF_QUEUES => CompletionResult::success(0),
            FEATURE_VOLATILE_WRITE_CACHE => CompletionResult::generic(SC_INVALID_FIELD),
            0x02 => CompletionResult::success(0),
            _ => CompletionResult::generic(SC_INVALID_FIELD),
        }
    }

    fn create_io_cq(&mut self, base: u64, cdw10: u32, cdw11: u32) -> CompletionResult {
        let qid = (cdw10 & 0xFFFF) as u16;
        let entries = ((cdw10 >> 16) as u16).saturating_add(1);
        let physically_contiguous = (cdw11 & 1) != 0;
        let interrupt_enabled = (cdw11 & 2) != 0;
        let vector = (cdw11 >> 16) as u16;
        if qid == 0 || qid > MAX_IO_QUEUES || self.io_cqs.contains_key(&qid) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_ID);
        }
        if !(2..=MAX_QUEUE_ENTRIES).contains(&entries) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_SIZE);
        }
        // IV is transport-specific. This controller has no transport binding,
        // so the field must be zero regardless of IEN. If enabled, only vector
        // zero can be delivered by the currently registered interrupt sink.
        if vector != 0 {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_INTERRUPT_VECTOR);
        }
        if !physically_contiguous || base == 0 || base % PAGE_SIZE != 0
            || (cdw11 & 0x0000_FFFC) != 0
            || (interrupt_enabled && self.interrupt_sink.is_none())
            || self.queue_range_conflicts(base, u64::from(entries) * CQ_ENTRY_SIZE as u64)
        {
            return CompletionResult::generic(SC_INVALID_FIELD);
        }
        let queue_bytes = usize::from(entries) * CQ_ENTRY_SIZE;
        if self.memory.validate_range(base, queue_bytes).is_err() {
            return CompletionResult::generic(SC_DATA_TRANSFER);
        }
        self.io_cqs.insert(qid, CompletionQueue {
            base, entries, head: 0, tail: 0, phase: true,
            interrupt_enabled, interrupt_vector: if interrupt_enabled { vector } else { 0 },
        });
        CompletionResult::success(0)
    }

    fn create_io_sq(&mut self, base: u64, cdw10: u32, cdw11: u32, cdw12: u32) -> CompletionResult {
        let qid = (cdw10 & 0xFFFF) as u16;
        let entries = ((cdw10 >> 16) as u16).saturating_add(1);
        let physically_contiguous = (cdw11 & 1) != 0;
        let cqid = (cdw11 >> 16) as u16;
        if qid == 0 || qid > MAX_IO_QUEUES || self.io_sqs.contains_key(&qid) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_ID);
        }
        if !(2..=MAX_QUEUE_ENTRIES).contains(&entries) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_SIZE);
        }
        if cqid == 0 || cqid > MAX_IO_QUEUES {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_ID);
        }
        if !self.io_cqs.contains_key(&cqid) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_COMPLETION_QUEUE_INVALID);
        }
        // With no SQ Associations capability advertised, NVMSETID is ignored
        // as specified. The upper 16 bits of CDW12 remain reserved.
        if (cdw12 & 0xFFFF_0000) != 0
            || !physically_contiguous || base == 0 || base % PAGE_SIZE != 0
            || (cdw11 & 0x0000_FFF8) != 0
            || self.queue_range_conflicts(base, u64::from(entries) * SQ_ENTRY_SIZE as u64)
        {
            return CompletionResult::generic(SC_INVALID_FIELD);
        }
        let queue_bytes = usize::from(entries) * SQ_ENTRY_SIZE;
        if self.memory.validate_range(base, queue_bytes).is_err() {
            return CompletionResult::generic(SC_DATA_TRANSFER);
        }
        self.io_sqs.insert(qid, SubmissionQueue { base, entries, head: 0, tail: 0 });
        CompletionResult::success(0)
    }

    fn queue_range_conflicts(&self, base: u64, length: u64) -> bool {
        if base.checked_add(length).is_none() { return true; }
        let overlaps = |other_base: u64, other_length: u64| ranges_overlap(base, length, other_base, other_length);
        if let Some(queue) = self.admin_sq {
            if overlaps(queue.base, u64::from(queue.entries) * SQ_ENTRY_SIZE as u64) { return true; }
        }
        if let Some(queue) = self.admin_cq {
            if overlaps(queue.base, u64::from(queue.entries) * CQ_ENTRY_SIZE as u64) { return true; }
        }
        for queue in self.io_sqs.values() {
            if overlaps(queue.base, u64::from(queue.entries) * SQ_ENTRY_SIZE as u64) { return true; }
        }
        for queue in self.io_cqs.values() {
            if overlaps(queue.base, u64::from(queue.entries) * CQ_ENTRY_SIZE as u64) { return true; }
        }
        false
    }

    fn delete_io_sq(&mut self, qid: u16) -> CompletionResult {
        if qid == 0 || qid > MAX_IO_QUEUES || !self.io_sqs.contains_key(&qid) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_ID);
        }
        // This synchronous prototype does not synthesize Abort completions for
        // outstanding commands. Refuse deletion until the SQ is drained rather
        // than silently dropping commands when its CQ is full.
        if self.io_sqs.get(&qid).map(|queue| queue.head != queue.tail).unwrap_or(true) {
            return CompletionResult::generic(SC_COMMAND_SEQUENCE_ERROR);
        }
        self.io_sqs.remove(&qid);
        CompletionResult::success(0)
    }

    fn delete_io_cq(&mut self, qid: u16) -> CompletionResult {
        if qid == 0 || qid > MAX_IO_QUEUES || !self.io_cqs.contains_key(&qid) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_ID);
        }
        if self.io_sqs.contains_key(&qid) {
            return CompletionResult::error(SCT_COMMAND_SPECIFIC, SC_INVALID_QUEUE_DELETION);
        }
        self.io_cqs.remove(&qid);
        CompletionResult::success(0)
    }

    fn fill_active_namespace_list(&self, starting_nsid: u32, data: &mut [u8]) -> Result<(), ()> {
        if data.len() < PAGE_SIZE as usize { return Err(()); }
        data.fill(0);
        // CNS=2 reports active namespace identifiers greater than the supplied NSID.
        if starting_nsid < 1 {
            write_u32(data, 0, 1);
        }
        Ok(())
    }

    fn get_log_page(&self, command: &[u8; SQ_ENTRY_SIZE]) -> CompletionResult {
        let nsid = read_u32(command, 4);
        let mptr = read_u64(command, 16);
        let prp1 = read_u64(command, 24);
        let prp2 = read_u64(command, 32);
        let cdw10 = read_u32(command, 40);
        let cdw11 = read_u32(command, 44);
        let lid = (cdw10 & 0xFF) as u8;
        let lsp = (cdw10 >> 8) & 0x7F;
        let numd = u64::from(cdw10 >> 16) | (u64::from(cdw11 & 0xFFFF) << 16);
        let requested_bytes = match numd.checked_add(1).and_then(|dwords| dwords.checked_mul(4))
            .and_then(|bytes| usize::try_from(bytes).ok())
        {
            Some(length) if length > 0 && length <= PAGE_SIZE as usize => length,
            _ => return CompletionResult::generic(SC_INVALID_FIELD),
        };
        if mptr != 0 || prp1 == 0
            || lsp != 0 || (cdw11 >> 16) != 0
            || read_u64(command, 48) != 0 || read_u32(command, 56) != 0 || read_u32(command, 60) != 0
        {
            return CompletionResult::generic(SC_INVALID_FIELD);
        }
        if nsid != 0 && nsid != 1 && nsid != u32::MAX {
            return CompletionResult::generic(SC_INVALID_NAMESPACE);
        }
        let log_length = match lid {
            0x01 => 64usize,  // ELPE=0: one 64-byte Error Information entry.
            0x02 => 512usize, // SMART / Health Information log.
            _ => return CompletionResult::generic(SC_INVALID_FIELD),
        };
        let mut data = vec![0u8; requested_bytes];
        // The supported log pages have a fixed-size zero-valued baseline. Bytes
        // beyond the page end are zero-filled for bounded, deterministic reads.
        let copy_len = requested_bytes.min(log_length);
        data[..copy_len].fill(0);
        if self.write_prp_payload(prp1, prp2, &data).is_err() {
            CompletionResult::generic(SC_DATA_TRANSFER)
        } else {
            CompletionResult::success(0)
        }
    }

    fn fill_controller_identify(&self, data: &mut [u8]) -> Result<(), ()> {
        if data.len() < PAGE_SIZE as usize { return Err(()); }
        write_u16(data, 0, 0x1D1D); // Experimental vendor identifier.
        write_u16(data, 2, 0x1D1D);
        write_ascii_padded(data, 4, 20, "JITARA00000000000001");
        write_ascii_padded(data, 24, 40, "JitaraVM Virtual NVMe");
        write_ascii_padded(data, 64, 8, "0.9.3");
        write_u16(data, 78, 1); // Controller Identifier.
        write_u32(data, 80, 0x0002_0000); // NVMe 2.0 revision.
        data[77] = 8; // MDTS: 2^8 * 4 KiB = 1 MiB.
        data[261] = 0; // LPA: no optional log-page features.
        data[262] = 0; // ELPE=0: one Error Information log entry.
        data[512] = 0x66; // 64-byte submission entries.
        data[513] = 0x44; // 16-byte completion entries.
        write_u32(data, 516, 1); // One namespace.
        data[525] = 0; // VWC=0: no volatile write cache is advertised.
        Ok(())
    }

    fn fill_namespace_identify(&self, data: &mut [u8]) -> Result<(), ()> {
        let geometry = self.backend.geometry();
        let lbads = match geometry.sector_size {
            512 => 9,
            4096 => 12,
            _ => return Err(()),
        };
        if data.len() < PAGE_SIZE as usize || geometry.sector_count == 0 { return Err(()); }
        write_u64(data, 0, geometry.sector_count);
        write_u64(data, 8, geometry.sector_count);
        write_u64(data, 16, geometry.sector_count);
        data[25] = 0; // NLBAF: one format (zero based).
        data[26] = 0; // FLBAS: format 0.
        write_u16(data, 128, 0); // Metadata size.
        data[130] = lbads;
        data[131] = 0; // Relative performance: best.
        Ok(())
    }

    fn execute_io(&self, command: &[u8; SQ_ENTRY_SIZE]) -> CompletionResult {
        let opcode = command[0];
        let nsid = read_u32(command, 4);
        if nsid != 1 && nsid != u32::MAX {
            return CompletionResult::generic(SC_INVALID_NAMESPACE);
        }
        let mptr = read_u64(command, 16);
        let prp1 = read_u64(command, 24);
        let prp2 = read_u64(command, 32);
        let cdw10 = read_u32(command, 40);
        let cdw11 = read_u32(command, 44);
        let cdw12 = read_u32(command, 48);
        let cdw13 = read_u32(command, 52);
        let cdw14 = read_u32(command, 56);
        let cdw15 = read_u32(command, 60);

        match opcode {
            NVM_FLUSH => {
                // NSID=FFFFFFFFh requests a flush of all namespaces; this
                // controller has one namespace, so it is equivalent to NSID=1.
                if mptr != 0 || prp1 != 0 || prp2 != 0
                    || cdw10 != 0 || cdw11 != 0 || cdw12 != 0
                    || cdw13 != 0 || cdw14 != 0 || cdw15 != 0
                {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                match self.backend.flush() {
                    Ok(()) => CompletionResult::success(0),
                    Err(_) => CompletionResult::generic(SC_INTERNAL),
                }
            }
            NVM_READ | NVM_WRITE => {
                if nsid != 1 {
                    return CompletionResult::generic(SC_INVALID_NAMESPACE);
                }
                // This namespace exposes no metadata, protection information or
                // directives. NLB, LR and FUA are accepted; LR is a no-op because
                // the software backend has no retry policy. Read DSM hints are
                // accepted but ignored (low 8 bits of CDW13 only).
                const ALLOWED_CDW12: u32 = 0xC000_FFFF;
                if mptr != 0
                    || (cdw12 & !ALLOWED_CDW12) != 0
                    || (opcode == NVM_WRITE && cdw13 != 0)
                    || (opcode == NVM_READ && (cdw13 & !0xFF) != 0)
                    || cdw14 != 0 || cdw15 != 0
                {
                    return CompletionResult::generic(SC_INVALID_FIELD);
                }
                let geometry = self.backend.geometry();
                let slba = u64::from(cdw10) | (u64::from(cdw11) << 32);
                let nlb = u64::from(cdw12 & 0xFFFF) + 1;
                let byte_len = match nlb.checked_mul(u64::from(geometry.sector_size))
                    .and_then(|n| usize::try_from(n).ok())
                {
                    Some(length) if length > 0 && length <= MAX_TRANSFER_BYTES => length,
                    _ => return CompletionResult::generic(SC_INVALID_FIELD),
                };
                let mut data = vec![0u8; byte_len];
                if opcode == NVM_READ {
                    if (cdw12 & NVM_FUA) != 0 && self.backend.flush().is_err() {
                        return CompletionResult::generic(SC_INTERNAL);
                    }
                    if let Err(error) = self.backend.read_sectors(slba, &mut data) {
                        return match error {
                            BlockError::OutOfRange => CompletionResult::generic(SC_LBA_RANGE),
                            _ => CompletionResult::generic(SC_INTERNAL),
                        };
                    }
                    if self.write_prp_payload(prp1, prp2, &data).is_err() {
                        return CompletionResult::generic(SC_DATA_TRANSFER);
                    }
                    CompletionResult::success(0)
                } else {
                    if self.read_prp_payload(prp1, prp2, &mut data).is_err() {
                        return CompletionResult::generic(SC_DATA_TRANSFER);
                    }
                    if let Err(error) = self.backend.write_sectors(slba, &data) {
                        return match error {
                            BlockError::ReadOnly => CompletionResult::error(SCT_MEDIA, SC_WRITE_FAULT),
                            BlockError::OutOfRange => CompletionResult::generic(SC_LBA_RANGE),
                            _ => CompletionResult::generic(SC_INTERNAL),
                        };
                    }
                    if (cdw12 & NVM_FUA) != 0 && self.backend.flush().is_err() {
                        return CompletionResult::generic(SC_INTERNAL);
                    }
                    CompletionResult::success(0)
                }
            }
            _ => CompletionResult::generic(SC_INVALID_OPCODE),
        }
    }

    fn read_prp_payload(&self, prp1: u64, prp2: u64, output: &mut [u8]) -> Result<(), GuestMemoryError> {
        let segments = self.prp_segments(prp1, prp2, output.len())?;
        let mut offset = 0usize;
        for (address, length) in segments {
            self.memory.read(address, &mut output[offset..offset + length])?;
            offset += length;
        }
        Ok(())
    }

    fn write_prp_payload(&self, prp1: u64, prp2: u64, input: &[u8]) -> Result<(), GuestMemoryError> {
        let segments = self.prp_segments(prp1, prp2, input.len())?;
        let mut offset = 0usize;
        for (address, length) in segments {
            self.memory.write(address, &input[offset..offset + length])?;
            offset += length;
        }
        Ok(())
    }

    /// Resolve PRP1/PRP2 into a bounded list of guest-physical byte ranges.
    /// A single PRP-list page is supported; chained PRP lists and SGL are not.
    fn prp_segments(&self, prp1: u64, prp2: u64, total_len: usize) -> Result<Vec<(u64, usize)>, GuestMemoryError> {
        if total_len == 0 || total_len > MAX_TRANSFER_BYTES || prp1 == 0 {
            return Err(GuestMemoryError::OutOfRange);
        }
        let page_size = PAGE_SIZE as usize;
        let first_offset = (prp1 % PAGE_SIZE) as usize;
        let first_len = total_len.min(page_size - first_offset);
        let mut segments = vec![(prp1, first_len)];
        let mut remaining = total_len - first_len;
        if remaining == 0 {
            self.validate_prp_segments(&segments, None)?;
            return Ok(segments);
        }
        if prp2 == 0 || prp2 % PAGE_SIZE != 0 {
            return Err(GuestMemoryError::OutOfRange);
        }
        if remaining <= page_size {
            segments.push((prp2, remaining));
            self.validate_prp_segments(&segments, None)?;
            return Ok(segments);
        }

        let page_count = (remaining + page_size - 1) / page_size;
        if page_count > MAX_PRP_LIST_ENTRIES {
            return Err(GuestMemoryError::OutOfRange);
        }
        let list_bytes_len = page_count.checked_mul(8).ok_or(GuestMemoryError::AddressOverflow)?;
        let list_end = prp2.checked_add(PAGE_SIZE).ok_or(GuestMemoryError::AddressOverflow)?;
        self.memory.validate_range(prp2, page_size)?;
        let mut list_bytes = vec![0u8; list_bytes_len];
        self.memory.read(prp2, &mut list_bytes)?;
        for index in 0..page_count {
            let address = read_u64(&list_bytes, index * 8);
            if address == 0 || address % PAGE_SIZE != 0 {
                return Err(GuestMemoryError::OutOfRange);
            }
            let length = remaining.min(page_size);
            segments.push((address, length));
            remaining -= length;
        }
        if remaining != 0 {
            return Err(GuestMemoryError::OutOfRange);
        }
        // A PRP list must not alias any data buffer in this bounded model.
        self.validate_prp_segments(&segments, Some((prp2, list_end)))?;
        Ok(segments)
    }

    /// Preflight every DMA segment before the caller starts transferring data.
    /// This prevents a malformed later PRP page from producing a partial DMA.
    fn validate_prp_segments(
        &self,
        segments: &[(u64, usize)],
        prp_list_range: Option<(u64, u64)>,
    ) -> Result<(), GuestMemoryError> {
        for (index, (address, length)) in segments.iter().enumerate() {
            let end = address.checked_add(*length as u64).ok_or(GuestMemoryError::AddressOverflow)?;
            if let Some((list_start, list_end)) = prp_list_range {
                if *address < list_end && list_start < end {
                    return Err(GuestMemoryError::OutOfRange);
                }
            }
            // A malformed PRP list must not map multiple portions of one DMA
            // transfer onto the same guest-physical bytes. Reject aliases
            // before any payload copy so READ cannot silently overwrite itself
            // and WRITE cannot duplicate one guest range into several LBAs.
            for (prior_address, prior_length) in &segments[..index] {
                let prior_end = prior_address
                    .checked_add(*prior_length as u64)
                    .ok_or(GuestMemoryError::AddressOverflow)?;
                if *address < prior_end && *prior_address < end {
                    return Err(GuestMemoryError::OutOfRange);
                }
            }
            self.memory.validate_range(*address, *length)?;
        }
        Ok(())
    }
}

/// A bounded contiguous guest-physical RAM implementation used by diagnostics
/// and controller unit tests. The production Guest RAM/MMU backend will replace
/// this with the emulator's real RAM mapping.
pub struct LinearGuestMemory {
    bytes: std::sync::Mutex<Vec<u8>>,
}

impl LinearGuestMemory {
    pub fn new(size: usize) -> Result<Self, NvmeError> {
        if size < 0x20_000 || size > 256 * 1024 * 1024 {
            return Err(NvmeError::InvalidConfiguration);
        }
        Ok(Self { bytes: std::sync::Mutex::new(vec![0; size]) })
    }
}

impl GuestPhysicalMemory for LinearGuestMemory {
    fn validate_range(&self, address: u64, length: usize) -> Result<(), GuestMemoryError> {
        let start = usize::try_from(address).map_err(|_| GuestMemoryError::AddressOverflow)?;
        let end = start.checked_add(length).ok_or(GuestMemoryError::AddressOverflow)?;
        let bytes = self.bytes.lock().unwrap_or_else(|p| p.into_inner());
        if end > bytes.len() { return Err(GuestMemoryError::OutOfRange); }
        Ok(())
    }

    fn read(&self, address: u64, output: &mut [u8]) -> Result<(), GuestMemoryError> {
        let start = usize::try_from(address).map_err(|_| GuestMemoryError::AddressOverflow)?;
        let end = start.checked_add(output.len()).ok_or(GuestMemoryError::AddressOverflow)?;
        let bytes = self.bytes.lock().unwrap_or_else(|p| p.into_inner());
        if end > bytes.len() { return Err(GuestMemoryError::OutOfRange); }
        output.copy_from_slice(&bytes[start..end]);
        Ok(())
    }

    fn write(&self, address: u64, input: &[u8]) -> Result<(), GuestMemoryError> {
        let start = usize::try_from(address).map_err(|_| GuestMemoryError::AddressOverflow)?;
        let end = start.checked_add(input.len()).ok_or(GuestMemoryError::AddressOverflow)?;
        let mut bytes = self.bytes.lock().unwrap_or_else(|p| p.into_inner());
        if end > bytes.len() { return Err(GuestMemoryError::OutOfRange); }
        bytes[start..end].copy_from_slice(input);
        Ok(())
    }
}

fn map_guest_bus_error(error: crate::guest_bus::GuestBusError) -> NvmeError {
    match error {
        crate::guest_bus::GuestBusError::Pci(crate::pci_nvme::PciNvmeError::Nvme(inner)) => inner,
        crate::guest_bus::GuestBusError::Ram => NvmeError::GuestMemory,
        _ => NvmeError::InvalidRegister,
    }
}

/// End-to-end software machine-bus diagnostic:
/// Guest ECAM config -> PCI BAR0 -> NVMe Admin/I/O queues -> PRP DMA -> the
/// same GuestRam instance exposed to the machine bus -> Native BlockDevice.
/// This does not execute a Guest CPU, implement Guest VA translation/IOMMU,
/// or claim a complete PCIe transport or Windows-ready NVMe driver interface.
pub fn probe_block_device_through_nvme(backend: Arc<dyn BlockDevice>) -> Result<String, NvmeError> {
    let geometry = backend.geometry();
    if !matches!(geometry.sector_size, 512 | 4096) || geometry.sector_count == 0 {
        return Err(NvmeError::InvalidConfiguration);
    }

    let guest_ram = Arc::new(
        crate::guest_memory::GuestRam::new(0, 2 * 1024 * 1024)
            .map_err(|_| NvmeError::InvalidConfiguration)?,
    );
    let controller = NvmeController::new(guest_ram.clone(), backend.clone(), None);
    let pci_function = crate::pci_nvme::PciNvmeFunction::new(controller);
    let root = crate::guest_bus::GuestPciRootComplex::new(pci_function);
    let bus = crate::guest_bus::GuestSystemBus::new(guest_ram.clone(), root)
        .map_err(map_guest_bus_error)?;

    let function_ecam = crate::guest_bus::GUEST_ECAM_BASE
        + (u64::from(crate::guest_bus::GUEST_NVME_DEVICE) << 15)
        + (u64::from(crate::guest_bus::GUEST_NVME_FUNCTION) << 12);
    // Enumerate and configure the endpoint through the physical ECAM window.
    let identity = bus.read_u32(function_ecam).map_err(map_guest_bus_error)?;
    if identity & 0xFFFF != 0x1D1D || identity >> 16 != 0x0001 {
        return Err(NvmeError::InvalidConfiguration);
    }
    bus.write_u32(
        function_ecam + 0x10,
        (crate::guest_bus::GUEST_NVME_BAR0_BASE as u32) | 0x4,
    ).map_err(map_guest_bus_error)?;
    bus.write_u32(function_ecam + 0x14, 0).map_err(map_guest_bus_error)?;
    bus.write_u16(function_ecam + 0x04, 0x0006).map_err(map_guest_bus_error)?; // MSE + BME.

    let bar = crate::guest_bus::GUEST_NVME_BAR0_BASE;
    bus.write_u32(bar + BAR0_AQA, 7 | (7 << 16)).map_err(map_guest_bus_error)?;
    bus.write_u64(bar + BAR0_ASQ, 0x1000).map_err(map_guest_bus_error)?;
    bus.write_u64(bar + BAR0_ACQ, 0x2000).map_err(map_guest_bus_error)?;
    bus.write_u32(bar + BAR0_CC, 1 | (6 << 16) | (4 << 20)).map_err(map_guest_bus_error)?;
    if bus.read_u32(bar + BAR0_CSTS).map_err(map_guest_bus_error)? & CSTS_RDY == 0 {
        return Err(NvmeError::InvalidConfiguration);
    }

    let mut identify_controller = [0u8; SQ_ENTRY_SIZE];
    identify_controller[0] = ADMIN_IDENTIFY;
    write_u16(&mut identify_controller, 2, 1);
    write_u64(&mut identify_controller, 24, 0x4000);
    write_u32(&mut identify_controller, 40, 1); // CNS=1: Identify Controller.
    bus.write_physical(0x1000, &identify_controller).map_err(map_guest_bus_error)?;
    bus.write_u32(bar + BAR0_DOORBELL, 1).map_err(map_guest_bus_error)?;
    let controller_cqe = read_completion(&*guest_ram, 0x2000)?;
    if completion_status(controller_cqe) != 0 || read_u16(&controller_cqe, 12) != 1 {
        return Err(NvmeError::InvalidConfiguration);
    }
    let id_ctrl = read_guest(&*guest_ram, 0x4000, 4096)?;
    if read_u16(&id_ctrl, 0) != 0x1D1D || read_u32(&id_ctrl, 516) != 1 {
        return Err(NvmeError::InvalidConfiguration);
    }

    let mut identify_namespace = [0u8; SQ_ENTRY_SIZE];
    identify_namespace[0] = ADMIN_IDENTIFY;
    write_u16(&mut identify_namespace, 2, 2);
    write_u32(&mut identify_namespace, 4, 1);
    write_u64(&mut identify_namespace, 24, 0x5000);
    write_u32(&mut identify_namespace, 40, 0); // CNS=0: Identify Namespace.
    bus.write_physical(0x1040, &identify_namespace).map_err(map_guest_bus_error)?;
    bus.write_u32(bar + BAR0_DOORBELL, 2).map_err(map_guest_bus_error)?;
    let namespace_cqe = read_completion(&*guest_ram, 0x2010)?;
    if completion_status(namespace_cqe) != 0 || read_u16(&namespace_cqe, 12) != 2 {
        return Err(NvmeError::InvalidConfiguration);
    }
    let id_ns = read_guest(&*guest_ram, 0x5000, 4096)?;
    if read_u64(&id_ns, 0) != geometry.sector_count {
        return Err(NvmeError::InvalidConfiguration);
    }

    let mut create_cq = [0u8; SQ_ENTRY_SIZE];
    create_cq[0] = ADMIN_CREATE_IO_CQ;
    write_u16(&mut create_cq, 2, 3);
    write_u64(&mut create_cq, 24, 0x8000);
    write_u32(&mut create_cq, 40, (7 << 16) | 1);
    write_u32(&mut create_cq, 44, 1); // PC=1, polling mode, IV=0.
    bus.write_physical(0x1080, &create_cq).map_err(map_guest_bus_error)?;
    bus.write_u32(bar + BAR0_DOORBELL, 3).map_err(map_guest_bus_error)?;

    let mut create_sq = [0u8; SQ_ENTRY_SIZE];
    create_sq[0] = ADMIN_CREATE_IO_SQ;
    write_u16(&mut create_sq, 2, 4);
    write_u64(&mut create_sq, 24, 0x9000);
    write_u32(&mut create_sq, 40, (7 << 16) | 1);
    write_u32(&mut create_sq, 44, (1 << 16) | 1); // CQID=1, PC=1.
    bus.write_physical(0x10C0, &create_sq).map_err(map_guest_bus_error)?;
    bus.write_u32(bar + BAR0_DOORBELL, 4).map_err(map_guest_bus_error)?;
    let admin_cqe = read_completion(&*guest_ram, 0x2030)?;
    if completion_status(admin_cqe) != 0 {
        return Err(NvmeError::InvalidConfiguration);
    }

    let transfer_len = geometry.sector_size as usize;
    let mut read_cmd = [0u8; SQ_ENTRY_SIZE];
    read_cmd[0] = NVM_READ;
    write_u16(&mut read_cmd, 2, 5);
    write_u32(&mut read_cmd, 4, 1);
    write_u64(&mut read_cmd, 24, 0xA000);
    write_u32(&mut read_cmd, 40, 0); // SLBA=0.
    write_u32(&mut read_cmd, 48, 0); // NLB=0 means one logical block.
    bus.write_physical(0x9000, &read_cmd).map_err(map_guest_bus_error)?;
    bus.write_u32(bar + BAR0_DOORBELL + 8, 1).map_err(map_guest_bus_error)?;
    let io_cqe = read_completion(&*guest_ram, 0x8000)?;
    if completion_status(io_cqe) != 0 || read_u16(&io_cqe, 10) != 1 {
        return Err(NvmeError::InvalidConfiguration);
    }
    let mut guest_sector = vec![0u8; transfer_len];
    bus.read_physical(0xA000, &mut guest_sector).map_err(map_guest_bus_error)?;
    let mut expected_sector = vec![0u8; transfer_len];
    backend.read_sectors(0, &mut expected_sector).map_err(|_| NvmeError::InvalidConfiguration)?;
    if guest_sector != expected_sector {
        return Err(NvmeError::InvalidConfiguration);
    }

    Ok(format!(
        "PASS：Guest 物理总线端到端软件验证通过\nECAM：Guest 物理地址 → PCI 配置空间 → NVMe Type-0 Function\nMMIO：Guest BAR0 地址 → PCI Memory Space / Bus Master → NVMe 控制器寄存器\nDMA：NVMe PRP → 共享 GuestRam（与 GuestSystemBus 同一 RAM 对象）\nBlock：NVMe READ LBA 0 → Rust Native BlockDevice → RAW 后端，读取数据与后端逐字节一致\n容量：{} bytes · 逻辑扇区：{} bytes · 读取：{} bytes\n边界：单 PCI bus / 单 NVMe function / 单 namespace / 单 I/O queue pair；无 Guest CPU/完整 ARM64 MMU、无 IOMMU、无 MSI-X/GIC 中断传递。",
        geometry.capacity_bytes, geometry.sector_size, transfer_len
    ))
}

fn read_guest(memory: &dyn GuestPhysicalMemory, address: u64, length: usize) -> Result<Vec<u8>, NvmeError> {
    let mut bytes = vec![0u8; length];
    memory.read(address, &mut bytes).map_err(|_| NvmeError::GuestMemory)?;
    Ok(bytes)
}

fn read_completion(memory: &dyn GuestPhysicalMemory, address: u64) -> Result<[u8; CQ_ENTRY_SIZE], NvmeError> {
    let mut bytes = [0u8; CQ_ENTRY_SIZE];
    memory.read(address, &mut bytes).map_err(|_| NvmeError::GuestMemory)?;
    Ok(bytes)
}

fn completion_status(entry: &[u8; CQ_ENTRY_SIZE]) -> u16 {
    read_u16(entry, 14) & 0xFFFE
}

fn bytes_zero(bytes: &[u8], start: usize, end: usize) -> bool {
    bytes.get(start..end).map(|slice| slice.iter().all(|byte| *byte == 0)).unwrap_or(false)
}

fn ranges_overlap(a_base: u64, a_len: u64, b_base: u64, b_len: u64) -> bool {
    let Some(a_end) = a_base.checked_add(a_len) else { return true; };
    let Some(b_end) = b_base.checked_add(b_len) else { return true; };
    a_base < b_end && b_base < a_end
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
fn write_ascii_padded(bytes: &mut [u8], offset: usize, length: usize, value: &str) {
    let region = &mut bytes[offset..offset + length];
    region.fill(b' ');
    let source = value.as_bytes();
    let count = region.len().min(source.len());
    region[..count].copy_from_slice(&source[..count]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct TestMemory(Mutex<Vec<u8>>);
    impl TestMemory {
        fn new(size: usize) -> Self { Self(Mutex::new(vec![0; size])) }
        fn put(&self, address: u64, data: &[u8]) { self.write(address, data).unwrap(); }
        fn get(&self, address: u64, length: usize) -> Vec<u8> {
            let mut out = vec![0; length]; self.read(address, &mut out).unwrap(); out
        }
    }
    impl GuestPhysicalMemory for TestMemory {
        fn validate_range(&self, address: u64, length: usize) -> Result<(), GuestMemoryError> {
            let start = usize::try_from(address).map_err(|_| GuestMemoryError::AddressOverflow)?;
            let end = start.checked_add(length).ok_or(GuestMemoryError::AddressOverflow)?;
            if end > self.0.lock().unwrap().len() { return Err(GuestMemoryError::OutOfRange); }
            Ok(())
        }
        fn read(&self, address: u64, output: &mut [u8]) -> Result<(), GuestMemoryError> {
            let start = usize::try_from(address).map_err(|_| GuestMemoryError::AddressOverflow)?;
            let end = start.checked_add(output.len()).ok_or(GuestMemoryError::AddressOverflow)?;
            let memory = self.0.lock().unwrap();
            if end > memory.len() { return Err(GuestMemoryError::OutOfRange); }
            output.copy_from_slice(&memory[start..end]); Ok(())
        }
        fn write(&self, address: u64, input: &[u8]) -> Result<(), GuestMemoryError> {
            let start = usize::try_from(address).map_err(|_| GuestMemoryError::AddressOverflow)?;
            let end = start.checked_add(input.len()).ok_or(GuestMemoryError::AddressOverflow)?;
            let mut memory = self.0.lock().unwrap();
            if end > memory.len() { return Err(GuestMemoryError::OutOfRange); }
            memory[start..end].copy_from_slice(input); Ok(())
        }
    }

    struct TestDisk { bytes: Mutex<Vec<u8>>, sector_size: u32, writable: bool, flushes: Mutex<u32> }
    impl TestDisk {
        fn new(size: usize, sector_size: u32, writable: bool) -> Self {
            Self { bytes: Mutex::new(vec![0; size]), sector_size, writable, flushes: Mutex::new(0) }
        }
        fn fill(&self, offset: usize, data: &[u8]) { self.bytes.lock().unwrap()[offset..offset + data.len()].copy_from_slice(data); }
    }
    impl BlockDevice for TestDisk {
        fn geometry(&self) -> BlockGeometry {
            let size = self.bytes.lock().unwrap().len() as u64;
            BlockGeometry { capacity_bytes: size, sector_size: self.sector_size, sector_count: size / u64::from(self.sector_size), writable: self.writable }
        }
        fn read_sectors(&self, lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
            let start = usize::try_from(lba.checked_mul(u64::from(self.sector_size)).ok_or(BlockError::OffsetOverflow)?).map_err(|_| BlockError::OffsetOverflow)?;
            let end = start.checked_add(output.len()).ok_or(BlockError::OffsetOverflow)?;
            let data = self.bytes.lock().unwrap();
            if end > data.len() { return Err(BlockError::OutOfRange); }
            output.copy_from_slice(&data[start..end]); Ok(())
        }
        fn write_sectors(&self, lba: u64, input: &[u8]) -> Result<(), BlockError> {
            if !self.writable { return Err(BlockError::ReadOnly); }
            let start = usize::try_from(lba.checked_mul(u64::from(self.sector_size)).ok_or(BlockError::OffsetOverflow)?).map_err(|_| BlockError::OffsetOverflow)?;
            let end = start.checked_add(input.len()).ok_or(BlockError::OffsetOverflow)?;
            let mut data = self.bytes.lock().unwrap();
            if end > data.len() { return Err(BlockError::OutOfRange); }
            data[start..end].copy_from_slice(input); Ok(())
        }
        fn flush(&self) -> Result<(), BlockError> { *self.flushes.lock().unwrap() += 1; Ok(()) }
    }

    fn put32(command: &mut [u8; 64], offset: usize, value: u32) { write_u32(command, offset, value); }
    fn put64(command: &mut [u8; 64], offset: usize, value: u64) { write_u64(command, offset, value); }

    fn controller(disk: Arc<TestDisk>) -> (NvmeController, Arc<TestMemory>) {
        let memory = Arc::new(TestMemory::new(2 * 1024 * 1024));
        let controller = NvmeController::new(memory.clone(), disk, None);
        (controller, memory)
    }

    fn start(controller: &mut NvmeController) {
        // Admin SQ/CQ: 8 entries each (AQA uses zero-based sizes).
        controller.write_mmio(BAR0_AQA, 4, 7 | (7 << 16)).unwrap();
        controller.write_mmio(BAR0_ASQ, 8, 0x1000).unwrap();
        controller.write_mmio(BAR0_ACQ, 8, 0x2000).unwrap();
        controller.write_mmio(BAR0_CC, 4, 1 | (6 << 16) | (4 << 20)).unwrap();
        assert!(controller.is_ready());
    }

    fn admin_submit(controller: &mut NvmeController, memory: &TestMemory, slot: u16, tail: u16, command: &[u8; 64]) {
        memory.put(0x1000 + u64::from(slot) * 64, command);
        controller.write_mmio(BAR0_DOORBELL, 4, u64::from(tail)).unwrap();
    }

    fn make_identify(cid: u16, cns: u32, nsid: u32, data: u64) -> [u8; 64] {
        let mut cmd = [0u8; 64];
        cmd[0] = ADMIN_IDENTIFY; write_u16(&mut cmd, 2, cid); put32(&mut cmd, 4, nsid);
        put64(&mut cmd, 24, data); put32(&mut cmd, 40, cns); cmd
    }

    fn io_submit(controller: &mut NvmeController, memory: &TestMemory, slot: u16, tail: u16, command: &[u8; 64]) {
        memory.put(0x9000 + u64::from(slot) * 64, command);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, u64::from(tail)).unwrap();
    }

    fn create_io_queues_from(controller: &mut NvmeController, memory: &TestMemory, first_admin_slot: u16) {
        let cq_slot = first_admin_slot;
        let sq_slot = (first_admin_slot + 1) % 8;
        let cq_tail = (cq_slot + 1) % 8;
        let sq_tail = (sq_slot + 1) % 8;
        let mut cq = [0u8; 64]; cq[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut cq, 24, 0x8000); put32(&mut cq, 40, (7 << 16) | 1); put32(&mut cq, 44, 1); // PC=1, polling mode, IV=0.
        admin_submit(controller, memory, cq_slot, cq_tail, &cq);
        let mut sq = [0u8; 64]; sq[0] = ADMIN_CREATE_IO_SQ;
        put64(&mut sq, 24, 0x9000); put32(&mut sq, 40, (7 << 16) | 1); put32(&mut sq, 44, (1 << 16) | 1);
        admin_submit(controller, memory, sq_slot, sq_tail, &sq);
        assert!(controller.io_sqs.contains_key(&1));
        assert!(controller.io_cqs.contains_key(&1));
    }

    fn create_io_queues(controller: &mut NvmeController, memory: &TestMemory) {
        create_io_queues_from(controller, memory, 0);
    }

    #[test]
    fn unaligned_mmio_reads_are_rejected_before_register_decode() {
        let (controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        assert_eq!(controller.read_mmio(BAR0_CC + 1, 4), Err(NvmeError::UnalignedRegister));
        assert_eq!(controller.read_mmio(BAR0_DOORBELL + 1, 4), Err(NvmeError::UnalignedRegister));
    }

    #[test]
    fn reserved_and_unimplemented_optional_registers_read_zero() {
        let (controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        for offset in [0x18u64, 0x20, 0x38, 0x40, 0x0FF0] {
            assert_eq!(controller.read_mmio(offset, 4), Ok(0));
        }
    }

    #[test]
    fn capability_and_version_registers_match_advertised_minimal_controller() {
        let (controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        let cap = controller.read_mmio(BAR0_CAP, 8).unwrap();
        assert_eq!(cap & 0xFFFF, 63);
        assert_ne!(cap & (1 << 16), 0); // contiguous queues required
        assert_eq!(controller.read_mmio(BAR0_VS, 4).unwrap(), 0x0002_0000);
    }

    #[test]
    fn admin_queue_attributes_reserved_bits_are_rejected() {
        for reserved in [1u32 << 12, 1u32 << 28] {
            let (mut controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
            controller.write_mmio(BAR0_AQA, 4, u64::from(7 | (7 << 16) | reserved)).unwrap();
            controller.write_mmio(BAR0_ASQ, 8, 0x1000).unwrap();
            controller.write_mmio(BAR0_ACQ, 8, 0x2000).unwrap();
            assert_eq!(controller.write_mmio(BAR0_CC, 4, 1 | (6 << 16) | (4 << 20)), Err(NvmeError::InvalidConfiguration));
            assert_ne!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_CFS, 0);
        }
    }

    #[test]
    fn admin_queue_memory_must_be_dma_valid_guest_ram() {
        let (mut controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        controller.write_mmio(BAR0_AQA, 4, 7 | (7 << 16)).unwrap();
        controller.write_mmio(BAR0_ASQ, 8, 0x20_0000).unwrap(); // Exactly beyond the 2 MiB test RAM.
        controller.write_mmio(BAR0_ACQ, 8, 0x2000).unwrap();
        assert_eq!(controller.write_mmio(BAR0_CC, 4, 1 | (6 << 16) | (4 << 20)), Err(NvmeError::GuestMemory));
        assert_ne!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_CFS, 0);
    }

    #[test]
    fn invalid_cc_configuration_sets_controller_fatal_status() {
        let (mut controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        controller.write_mmio(BAR0_AQA, 4, 7 | (7 << 16)).unwrap();
        controller.write_mmio(BAR0_ASQ, 8, 0x1000).unwrap();
        controller.write_mmio(BAR0_ACQ, 8, 0x2000).unwrap();
        assert_eq!(controller.write_mmio(BAR0_CC, 4, 1 | (5 << 16) | (4 << 20)), Err(NvmeError::InvalidConfiguration));
        assert_ne!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_CFS, 0);
    }

    #[test]
    fn identify_controller_posts_completion_and_namespace_data() {
        let disk = Arc::new(TestDisk::new(2 * 1024 * 1024, 512, true));
        let (mut controller, memory) = controller(disk);
        start(&mut controller);
        let cmd = make_identify(0x1234, 1, 0, 0x4000);
        admin_submit(&mut controller, &memory, 0, 1, &cmd);
        let data = memory.get(0x4000, 4096);
        assert_eq!(read_u16(&data, 0), 0x1D1D);
        assert_eq!(&data[24..45], b"JitaraVM Virtual NVMe");
        let cq = memory.get(0x2000, 16);
        assert_eq!(read_u16(&cq, 12), 0x1234);
        assert_eq!(read_u16(&cq, 14) & 1, 1);
    }

    #[test]
    fn identify_namespace_reports_backend_capacity_and_lba_format() {
        let disk = Arc::new(TestDisk::new(2 * 1024 * 1024, 4096, true));
        let (mut controller, memory) = controller(disk);
        start(&mut controller);
        let cmd = make_identify(7, 0, 1, 0x4000);
        admin_submit(&mut controller, &memory, 0, 1, &cmd);
        let data = memory.get(0x4000, 4096);
        assert_eq!(read_u64(&data, 0), 512);
        assert_eq!(data[130], 12);
    }

    #[test]
    fn admin_queue_creation_and_number_of_queues_feature_work() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut feature = [0u8; 64]; feature[0] = ADMIN_SET_FEATURES;
        put32(&mut feature, 40, FEATURE_NUMBER_OF_QUEUES as u32);
        put32(&mut feature, 44, 0x0003_0003); // Request four each; controller allocates one each.
        admin_submit(&mut controller, &memory, 0, 1, &feature);
        let cqe = read_completion(&*memory, 0x2000).unwrap();
        assert_eq!(read_u32(&cqe, 0), 0); // one SQ and one CQ, zero based
        assert_eq!(completion_status(&cqe), 0);
        // Consume the feature completion before reusing its admin SQ slot.
        controller.write_mmio(BAR0_DOORBELL + 4, 4, 1).unwrap();
        create_io_queues_from(&mut controller, &memory, 1);
    }

    #[test]
    fn io_read_command_dma_writes_guest_buffer_and_completion() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        disk.fill(512, &[0xA5; 512]);
        let (mut controller, memory) = controller(disk);
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        let mut cmd = [0u8; 64]; cmd[0] = NVM_READ; put32(&mut cmd, 4, 1);
        put64(&mut cmd, 24, 0xA000); put32(&mut cmd, 40, 1); put32(&mut cmd, 48, 0);
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        assert_eq!(memory.get(0xA000, 512), vec![0xA5; 512]);
        let cqe = memory.get(0x8000, 16);
        assert_eq!(read_u16(&cqe, 12), 0);
        assert_eq!(read_u16(&cqe, 14) & 0xFFFE, 0);
    }

    #[test]
    fn io_write_command_reads_guest_prp_and_updates_backend() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        memory.put(0xA000, &[0x5C; 512]);
        let mut cmd = [0u8; 64]; cmd[0] = NVM_WRITE; put32(&mut cmd, 4, 1);
        put64(&mut cmd, 24, 0xA000); put32(&mut cmd, 40, 2); put32(&mut cmd, 48, 0);
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        assert_eq!(&disk.bytes.lock().unwrap()[1024..1536], &[0x5C; 512]);
    }

    #[test]
    fn flush_command_calls_backend_flush() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller); create_io_queues(&mut controller, &memory);
        let mut cmd = [0u8; 64]; cmd[0] = NVM_FLUSH; put32(&mut cmd, 4, 1);
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        assert_eq!(*disk.flushes.lock().unwrap(), 1);
    }

    #[test]
    fn flush_accepts_all_namespaces_nsid_for_single_namespace_controller() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        let mut cmd = [0u8; 64];
        cmd[0] = NVM_FLUSH;
        put32(&mut cmd, 4, u32::MAX);
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        assert_eq!(*disk.flushes.lock().unwrap(), 1);
        let cqe = memory.get(0x8000, 16);
        assert_eq!(read_u16(&cqe, 14) & 0xFFFE, 0);
    }

    #[test]
    fn prp_list_supports_unaligned_first_page_and_two_following_pages() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let (controller, memory) = controller(disk);
        let mut entries = [0u8; 16]; write_u64(&mut entries, 0, 0x9000); write_u64(&mut entries, 8, 0xA000);
        memory.put(0x8000, &entries);
        let segments = controller.prp_segments(0x4FF0, 0x8000, 0x2010).unwrap();
        assert_eq!(segments, vec![(0x4FF0, 16), (0x9000, 4096), (0xA000, 4096)]);
    }

    #[test]
    fn prp_dma_preflights_all_segments_before_writing_guest_memory() {
        let (controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        memory.put(0x1FF0, &[0xA5; 16]);
        let mut list = [0u8; 16];
        put64(&mut list, 0, 0x1E000);
        put64(&mut list, 8, 0x20_0000); // Exactly beyond the 2 MiB test RAM.
        memory.put(0x1D000, &list);
        let payload = vec![0x5A; 8192];
        let result = controller.write_prp_payload(0x1FF0, 0x1D000, &payload);
        assert_eq!(result, Err(GuestMemoryError::OutOfRange));
        assert_eq!(memory.get(0x1FF0, 16), vec![0xA5; 16]);
    }

    #[test]
    fn prp_list_must_not_alias_payload_segments() {
        let (controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        // PRP1 is one partial page; PRP2 points to the PRP list at 0x9000,
        // which also appears as the first payload page and is rejected.
        let mut list = [0u8; 16];
        put64(&mut list, 0, 0x9000);
        put64(&mut list, 8, 0xA000);
        memory.put(0x9000, &list);
        assert_eq!(controller.prp_segments(0x4FF0, 0x9000, 0x2010), Err(GuestMemoryError::OutOfRange));
    }

    #[test]
    fn prp_data_segments_must_not_alias_each_other() {
        let (controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));

        // The first listed page overlaps the final 16 bytes of PRP1.
        let mut overlaps_first = [0u8; 24];
        put64(&mut overlaps_first, 0, 0x4000);
        put64(&mut overlaps_first, 8, 0x9000);
        put64(&mut overlaps_first, 16, 0xA000);
        memory.put(0x8000, &overlaps_first);
        assert_eq!(
            controller.prp_segments(0x4FF0, 0x8000, 0x2010),
            Err(GuestMemoryError::OutOfRange)
        );

        // Two list entries must not describe the same guest-physical page.
        let mut duplicate_pages = [0u8; 24];
        put64(&mut duplicate_pages, 0, 0x9000);
        put64(&mut duplicate_pages, 8, 0x9000);
        put64(&mut duplicate_pages, 16, 0xA000);
        memory.put(0x8000, &duplicate_pages);
        assert_eq!(
            controller.prp_segments(0x4FF0, 0x8000, 0x2010),
            Err(GuestMemoryError::OutOfRange)
        );
    }

    #[test]
    fn prp_list_rejects_misaligned_entries_and_oversized_transfer() {
        let (controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        let mut entries = [0u8; 16]; write_u64(&mut entries, 0, 0x9001); write_u64(&mut entries, 8, 0xA000);
        memory.put(0x8000, &entries);
        assert_eq!(controller.prp_segments(0x4FF0, 0x8000, 0x2010), Err(GuestMemoryError::OutOfRange));
        assert_eq!(controller.prp_segments(0x1000, 0x2000, MAX_TRANSFER_BYTES + 1), Err(GuestMemoryError::OutOfRange));
    }

    #[test]
    fn queue_deletion_requires_submission_queue_to_be_deleted_first() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller); create_io_queues(&mut controller, &memory);
        let bad = controller.delete_io_cq(1);
        assert_eq!(bad.sct, SCT_COMMAND_SPECIFIC);
        assert_eq!(bad.sc, SC_INVALID_QUEUE_DELETION);
        assert_eq!(controller.delete_io_sq(1).sc, SC_SUCCESS);
        assert_eq!(controller.delete_io_cq(1).sc, SC_SUCCESS);
    }

    #[test]
    fn delete_io_sq_refuses_to_drop_pending_commands() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        controller.io_sqs.get_mut(&1).unwrap().tail = 1; // Model one unconsumed SQ entry.
        let result = controller.delete_io_sq(1);
        assert_eq!(result.sct, SCT_GENERIC);
        assert_eq!(result.sc, SC_COMMAND_SEQUENCE_ERROR);
        assert!(controller.io_sqs.contains_key(&1));
    }

    #[test]
    fn create_queue_errors_use_command_specific_status_codes() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);

        let mut bad_cq = [0u8; 64];
        bad_cq[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut bad_cq, 24, 0x8000);
        put32(&mut bad_cq, 40, (7 << 16) | 0); // QID=0: invalid queue identifier.
        put32(&mut bad_cq, 44, 1);
        admin_submit(&mut controller, &memory, 0, 1, &bad_cq);
        let cqe = memory.get(0x2000, 16);
        let status = read_u16(&cqe, 14);
        assert_eq!((status >> 9) & 0x7, SCT_COMMAND_SPECIFIC);
        assert_eq!((status >> 1) & 0xFF, SC_INVALID_QUEUE_ID);

        let mut bad_size = [0u8; 64];
        bad_size[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut bad_size, 24, 0x8000);
        put32(&mut bad_size, 40, 1); // QSIZE=0: invalid queue size.
        put32(&mut bad_size, 44, 1);
        admin_submit(&mut controller, &memory, 1, 2, &bad_size);
        let cqe = memory.get(0x2010, 16);
        let status = read_u16(&cqe, 14);
        assert_eq!((status >> 9) & 0x7, SCT_COMMAND_SPECIFIC);
        assert_eq!((status >> 1) & 0xFF, SC_INVALID_QUEUE_SIZE);
    }

    #[test]
    fn create_io_sq_ignores_nvmsetid_when_sq_associations_are_not_advertised() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut create_cq = [0u8; 64];
        create_cq[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut create_cq, 24, 0x8000);
        put32(&mut create_cq, 40, (7 << 16) | 1);
        put32(&mut create_cq, 44, 1);
        admin_submit(&mut controller, &memory, 0, 1, &create_cq);
        assert_eq!(completion_status(read_completion(&*memory, 0x2000).unwrap()), 0);

        let mut create_sq = [0u8; 64];
        create_sq[0] = ADMIN_CREATE_IO_SQ;
        put64(&mut create_sq, 24, 0x9000);
        put32(&mut create_sq, 40, (7 << 16) | 1);
        put32(&mut create_sq, 44, (1 << 16) | 1);
        put32(&mut create_sq, 48, 7); // Non-zero NVMSETID is ignored when the capability is absent.
        admin_submit(&mut controller, &memory, 1, 2, &create_sq);
        assert_eq!(completion_status(read_completion(&*memory, 0x2010).unwrap()), 0);
        assert!(controller.io_sqs.contains_key(&1));
    }

    #[test]
    fn read_fua_flushes_backend_and_accepts_read_dsm_hints() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let expected = vec![0x6B; 512];
        disk.fill(0, &expected);
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller);
        create_io_queues(&mut controller, &memory);

        let mut command = [0u8; 64];
        command[0] = NVM_READ;
        put32(&mut command, 4, 1);
        put64(&mut command, 24, 0xA000);
        put32(&mut command, 48, NVM_FUA); // One LBA, FUA=1.
        put32(&mut command, 52, 1 << 6); // Sequential-read DSM hint; advisory only.
        io_submit(&mut controller, &memory, 0, 1, &command);

        let cqe = read_completion(&*memory, 0x8000).unwrap();
        assert_eq!(completion_status(&cqe), 0);
        assert_eq!(*disk.flushes.lock().unwrap(), 1);
        assert_eq!(memory.get(0xA000, 512), expected);
    }

    #[test]
    fn write_fua_flushes_after_backend_write_and_accepts_limited_retry() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let payload = vec![0xC3; 512];
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        memory.put(0xA000, &payload);

        let mut command = [0u8; 64];
        command[0] = NVM_WRITE;
        put32(&mut command, 4, 1);
        put64(&mut command, 24, 0xA000);
        put32(&mut command, 48, NVM_FUA | (1 << 31)); // FUA and LR, one LBA.
        io_submit(&mut controller, &memory, 0, 1, &command);

        let cqe = read_completion(&*memory, 0x8000).unwrap();
        assert_eq!(completion_status(&cqe), 0);
        assert_eq!(*disk.flushes.lock().unwrap(), 1);
        assert_eq!(&disk.bytes.lock().unwrap()[..512], payload.as_slice());
    }

    #[test]
    fn unsupported_read_write_protection_and_directive_fields_are_rejected() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        create_io_queues(&mut controller, &memory);

        let cases = [
            (NVM_READ, 1 << 26, 0),   // PRINFO is not supported by this namespace.
            (NVM_WRITE, 1 << 20, 0),  // DTYPE is not advertised.
            (NVM_READ, 0, 1 << 8),    // Reserved high bits in Read CDW13.
            (NVM_WRITE, 0, 1),        // DSPEC is not implemented without directives.
        ];
        for (index, (opcode, cdw12, cdw13)) in cases.into_iter().enumerate() {
            let mut command = [0u8; 64];
            command[0] = opcode;
            put32(&mut command, 4, 1);
            put64(&mut command, 24, 0xA000);
            put32(&mut command, 48, cdw12);
            put32(&mut command, 52, cdw13);
            io_submit(&mut controller, &memory, index as u16, index as u16 + 1, &command);
            let cqe = read_completion(&*memory, 0x8000 + index as u64 * 16).unwrap();
            assert_eq!(completion_status(&cqe) >> 1, SC_INVALID_FIELD);
        }
    }

    #[test]
    fn fused_and_sgl_command_formats_are_rejected() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut admin = [0u8; 64];
        admin[0] = ADMIN_GET_FEATURES;
        admin[1] = 1; // FUSE is unsupported.
        put32(&mut admin, 40, FEATURE_NUMBER_OF_QUEUES as u32);
        admin_submit(&mut controller, &memory, 0, 1, &admin);
        let admin_cqe = read_completion(&*memory, 0x2000).unwrap();
        assert_eq!(completion_status(&admin_cqe) >> 1, SC_INVALID_FIELD);

        create_io_queues(&mut controller, &memory);
        for (index, flags) in [0x40u8, 0x80u8].into_iter().enumerate() {
            let mut command = [0u8; 64];
            command[0] = NVM_READ;
            command[1] = flags; // PSDT is not PRP, or reserved DW0 bit is set.
            put32(&mut command, 4, 1);
            put64(&mut command, 24, 0xA000);
            io_submit(&mut controller, &memory, index as u16, index as u16 + 1, &command);
            let cqe = read_completion(&*memory, 0x8000 + index as u64 * 16).unwrap();
            assert_eq!(completion_status(&cqe) >> 1, SC_INVALID_FIELD);
        }
    }

    #[test]
    fn invalid_namespace_and_opcode_are_reported() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller); create_io_queues(&mut controller, &memory);
        let mut cmd = [0u8; 64]; cmd[0] = NVM_READ; put32(&mut cmd, 4, 9);
        memory.put(0x9000, &cmd); controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        assert_eq!((read_u16(&memory.get(0x8000, 16), 14) >> 1) & 0xFF, SC_INVALID_NAMESPACE);
    }

    #[test]
    fn controller_shutdown_flushes_and_resets_cleanly() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let (mut controller, _) = controller(disk.clone());
        start(&mut controller);
        let shutdown_cc = controller.cc | (1 << 14); // Normal shutdown notification.
        controller.write_mmio(BAR0_CC, 4, u64::from(shutdown_cc)).unwrap();
        assert_eq!(*disk.flushes.lock().unwrap(), 1);
        assert_eq!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_SHST_MASK, CSTS_SHST_COMPLETE);
        assert!(!controller.is_ready());
        controller.write_mmio(BAR0_CC, 4, u64::from(controller.cc & !(CC_EN | CC_SHN_MASK))).unwrap();
        let csts = controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32;
        assert_eq!(csts & (CSTS_RDY | CSTS_SHST_MASK), 0);
        assert!(!controller.is_ready());
    }

    #[test]
    fn shutdown_waits_for_pending_admin_commands_and_allows_cq_drain() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller);
        for slot in 0..7u16 {
            let mut cmd = [0u8; 64];
            cmd[0] = ADMIN_GET_FEATURES;
            put32(&mut cmd, 40, FEATURE_NUMBER_OF_QUEUES as u32);
            admin_submit(&mut controller, &memory, slot, slot + 1, &cmd);
        }
        let mut eighth = [0u8; 64];
        eighth[0] = ADMIN_GET_FEATURES;
        put32(&mut eighth, 40, FEATURE_NUMBER_OF_QUEUES as u32);
        admin_submit(&mut controller, &memory, 7, 0, &eighth);
        assert_eq!(controller.sq_snapshot(0).unwrap().2, 7);

        let shutdown_cc = controller.cc | (1 << 14);
        controller.write_mmio(BAR0_CC, 4, u64::from(shutdown_cc)).unwrap();
        assert_eq!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_SHST_MASK, CSTS_SHST_PROCESSING);
        assert_eq!(controller.write_mmio(BAR0_CC, 4, u64::from(shutdown_cc & !CC_SHN_MASK)), Err(NvmeError::ControllerEnabled));
        assert_eq!(*disk.flushes.lock().unwrap(), 0);
        assert_eq!(controller.write_mmio(BAR0_DOORBELL, 4, 1), Err(NvmeError::ControllerEnabled));

        // The guest may advance CQ head while shutdown is processing. The
        // pending SQ command is consumed, then normal shutdown flush completes.
        controller.write_mmio(BAR0_DOORBELL + 4, 4, 1).unwrap();
        assert_eq!(controller.sq_snapshot(0).unwrap().2, 0);
        assert_eq!(*disk.flushes.lock().unwrap(), 1);
        assert_eq!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_SHST_MASK, CSTS_SHST_COMPLETE);
    }

    #[test]
    fn abrupt_shutdown_does_not_claim_a_final_flush() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let (mut controller, _) = controller(disk.clone());
        start(&mut controller);
        let shutdown_cc = controller.cc | (2 << 14);
        controller.write_mmio(BAR0_CC, 4, u64::from(shutdown_cc)).unwrap();
        assert_eq!(*disk.flushes.lock().unwrap(), 0);
        assert_eq!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_SHST_MASK, CSTS_SHST_COMPLETE);
    }

    #[derive(Default)]
    struct TestInterruptSink {
        vectors: std::sync::Mutex<Vec<u16>>,
    }

    impl NvmeInterruptSink for TestInterruptSink {
        fn raise(&self, vector: u16) {
            self.vectors.lock().unwrap().push(vector);
        }
    }

    #[test]
    fn io_completion_queue_vector_zero_uses_registered_interrupt_sink() {
        let memory = Arc::new(TestMemory::new(2 * 1024 * 1024));
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        let sink = Arc::new(TestInterruptSink::default());
        let mut controller = NvmeController::new(memory.clone(), disk, Some(sink.clone()));
        start(&mut controller);

        let mut cq = [0u8; 64];
        cq[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut cq, 24, 0x8000);
        put32(&mut cq, 40, (7 << 16) | 1);
        put32(&mut cq, 44, 3); // PC=1, IEN=1, transport vector 0.
        admin_submit(&mut controller, &memory, 0, 1, &cq);

        let mut sq = [0u8; 64];
        sq[0] = ADMIN_CREATE_IO_SQ;
        put64(&mut sq, 24, 0x9000);
        put32(&mut sq, 40, (7 << 16) | 1);
        put32(&mut sq, 44, (1 << 16) | 1);
        admin_submit(&mut controller, &memory, 1, 2, &sq);
        assert!(controller.io_sqs.contains_key(&1));
        sink.vectors.lock().unwrap().clear();

        let mut read = [0u8; 64];
        read[0] = NVM_READ;
        put32(&mut read, 4, 1);
        put64(&mut read, 24, 0xA000);
        put32(&mut read, 48, 0);
        memory.put(0x9000, &read);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        assert_eq!(*sink.vectors.lock().unwrap(), vec![0]);
    }

    #[test]
    fn io_queue_interrupts_require_a_registered_sink() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut create_cq = [0u8; 64];
        create_cq[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut create_cq, 24, 0x8000);
        put32(&mut create_cq, 40, (7 << 16) | 1);
        put32(&mut create_cq, 44, 3); // IEN=1, PC=1, vector 0.
        memory.put(0x1000, &create_cq);
        controller.write_mmio(BAR0_DOORBELL, 4, 1).unwrap();
        let cqe = memory.get(0x2000, 16);
        assert_eq!((read_u16(&cqe, 14) >> 1) & 0xFF, SC_INVALID_FIELD);
    }

    #[test]
    fn unsupported_cc_ams_and_reserved_bits_are_rejected() {
        for extra in [1 << 11, 1 << 24, 1 << 31, 1 << 1] {
            let (mut controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
            controller.write_mmio(BAR0_AQA, 4, 7 | (7 << 16)).unwrap();
            controller.write_mmio(BAR0_ASQ, 8, 0x1000).unwrap();
            controller.write_mmio(BAR0_ACQ, 8, 0x2000).unwrap();
            let cc = 1 | (6 << 16) | (4 << 20) | extra;
            assert_eq!(controller.write_mmio(BAR0_CC, 4, u64::from(cc)), Err(NvmeError::InvalidConfiguration));
            assert_ne!(controller.read_mmio(BAR0_CSTS, 4).unwrap() as u32 & CSTS_CFS, 0);
        }
    }

    #[test]
    fn identify_active_namespace_list_reports_namespace_one() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let cmd = make_identify(0x55, 2, 0, 0x4000);
        admin_submit(&mut controller, &memory, 0, 1, &cmd);
        let list = memory.get(0x4000, 4096);
        assert_eq!(read_u32(&list, 0), 1);
        assert_eq!(read_u32(&list, 4), 0);
    }

    #[test]
    fn get_log_page_returns_bounded_health_and_error_log_data() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut health = [0u8; 64];
        health[0] = ADMIN_GET_LOG_PAGE;
        put32(&mut health, 4, u32::MAX);
        put64(&mut health, 24, 0x4000);
        put32(&mut health, 40, 0x02 | (127 << 16)); // 128 dwords = 512 bytes.
        admin_submit(&mut controller, &memory, 0, 1, &health);
        assert!(memory.get(0x4000, 512).iter().all(|byte| *byte == 0));
        let health_cqe = memory.get(0x2000, 16);
        assert_eq!(read_u16(&health_cqe, 14) & 0xFFFE, 0);

        let mut errors = [0u8; 64];
        errors[0] = ADMIN_GET_LOG_PAGE;
        put32(&mut errors, 4, 0);
        put64(&mut errors, 24, 0x5000);
        put32(&mut errors, 40, 0x01 | (15 << 16)); // One 64-byte error entry.
        admin_submit(&mut controller, &memory, 1, 2, &errors);
        assert!(memory.get(0x5000, 64).iter().all(|byte| *byte == 0));
        let error_cqe = memory.get(0x2010, 16);
        assert_eq!(read_u16(&error_cqe, 14) & 0xFFFE, 0);
    }

    #[test]
    fn read_fua_flushes_backend_before_returning_data() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, true));
        disk.fill(0, &[0xA7; 512]);
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        let mut cmd = [0u8; 64];
        cmd[0] = NVM_READ;
        put32(&mut cmd, 4, 1);
        put64(&mut cmd, 24, 0xA000);
        put32(&mut cmd, 48, NVM_FUA);
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        assert_eq!(*disk.flushes.lock().unwrap(), 1);
        assert_eq!(memory.get(0xA000, 512), vec![0xA7; 512]);
    }

    #[test]
    fn read_rejects_unsupported_protection_information() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        let mut cmd = [0u8; 64];
        cmd[0] = NVM_READ;
        put32(&mut cmd, 4, 1);
        put64(&mut cmd, 24, 0xA000);
        put32(&mut cmd, 48, 1 << 26); // PRINFO is not supported by this namespace.
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        let cqe = memory.get(0x8000, 16);
        assert_eq!((read_u16(&cqe, 14) >> 1) & 0xFF, SC_INVALID_FIELD);
    }

    #[test]
    fn read_out_of_range_returns_lba_range_status() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        let mut cmd = [0u8; 64];
        cmd[0] = NVM_READ;
        put32(&mut cmd, 4, 1);
        put64(&mut cmd, 24, 0xA000);
        put32(&mut cmd, 40, 2048); // Namespace has 2048 sectors, so this is one past end.
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        let cqe = memory.get(0x8000, 16);
        assert_eq!((read_u16(&cqe, 14) >> 1) & 0xFF, SC_LBA_RANGE);
    }

    #[test]
    fn readonly_write_returns_media_write_fault_without_mutation() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, false));
        let (mut controller, memory) = controller(disk.clone());
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        memory.put(0xA000, &[0xCC; 512]);
        let mut cmd = [0u8; 64];
        cmd[0] = NVM_WRITE;
        put32(&mut cmd, 4, 1);
        put64(&mut cmd, 24, 0xA000);
        memory.put(0x9000, &cmd);
        controller.write_mmio(BAR0_DOORBELL + 8, 4, 1).unwrap();
        let cqe = memory.get(0x8000, 16);
        let status = read_u16(&cqe, 14);
        assert_eq!((status >> 9) & 0x7, SCT_MEDIA);
        assert_eq!((status >> 1) & 0xFF, SC_WRITE_FAULT);
        assert!(disk.bytes.lock().unwrap().iter().all(|byte| *byte == 0));
    }

    #[test]
    fn completion_queue_full_pauses_and_resumes_submission_processing() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        for slot in 0..7u16 {
            let mut cmd = [0u8; 64];
            cmd[0] = ADMIN_GET_FEATURES;
            put32(&mut cmd, 40, FEATURE_NUMBER_OF_QUEUES as u32);
            admin_submit(&mut controller, &memory, slot, slot + 1, &cmd);
        }
        let mut eighth = [0u8; 64];
        eighth[0] = ADMIN_GET_FEATURES;
        put32(&mut eighth, 40, FEATURE_NUMBER_OF_QUEUES as u32);
        admin_submit(&mut controller, &memory, 7, 0, &eighth);
        assert_eq!(controller.sq_snapshot(0).unwrap().2, 7); // Still pending while CQ is full.
        controller.write_mmio(BAR0_DOORBELL + 4, 4, 1).unwrap();
        assert_eq!(controller.sq_snapshot(0).unwrap().2, 0);
        assert_eq!(controller.cq_snapshot(0).unwrap().3, 0); // CQ tail wrapped.
        let final_cqe = memory.get(0x2000 + 7 * 16, 16);
        assert_eq!((read_u16(&final_cqe, 14) >> 1) & 0xFF, SC_SUCCESS);
    }

    #[test]
    fn completion_queue_interrupt_vector_is_restricted_to_zero() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut cq = [0u8; 64];
        cq[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut cq, 24, 0x8000);
        put32(&mut cq, 40, (7 << 16) | 1);
        put32(&mut cq, 44, (1 << 16) | 3); // IEN=1, IV=1; model only has vector 0.
        admin_submit(&mut controller, &memory, 0, 1, &cq);
        let cqe = memory.get(0x2000, 16);
        let status = read_u16(&cqe, 14);
        assert_eq!((status >> 9) & 0x7, SCT_COMMAND_SPECIFIC);
        assert_eq!((status >> 1) & 0xFF, SC_INVALID_INTERRUPT_VECTOR);
        assert!(!controller.io_cqs.contains_key(&1));
    }

    #[test]
    fn completion_queue_requires_zero_transport_specific_vector_when_interrupts_disabled() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut cq = [0u8; 64];
        cq[0] = ADMIN_CREATE_IO_CQ;
        put64(&mut cq, 24, 0x8000);
        put32(&mut cq, 40, (7 << 16) | 1);
        put32(&mut cq, 44, (7 << 16) | 1); // PC=1, IEN=0, nonzero transport-specific IV.
        admin_submit(&mut controller, &memory, 0, 1, &cq);
        let cqe = read_completion(&*memory, 0x2000).unwrap();
        assert_eq!(completion_status(&cqe) >> 1, SC_INVALID_INTERRUPT_VECTOR);
        assert!(!controller.io_cqs.contains_key(&1));
    }

    #[test]
    fn volatile_write_cache_feature_is_not_supported_when_vwc_is_zero() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        for (slot, opcode) in [(0u16, ADMIN_SET_FEATURES), (1u16, ADMIN_GET_FEATURES)] {
            let mut command = [0u8; 64];
            command[0] = opcode;
            put32(&mut command, 40, FEATURE_VOLATILE_WRITE_CACHE as u32);
            admin_submit(&mut controller, &memory, slot, slot + 1, &command);
            let cqe = read_completion(&*memory, 0x2000 + u64::from(slot) * 16).unwrap();
            assert_eq!(completion_status(&cqe) >> 1, SC_INVALID_FIELD);
        }
    }

    #[test]
    fn number_of_queues_feature_cannot_change_after_queue_creation() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        create_io_queues(&mut controller, &memory);
        let mut feature = [0u8; 64];
        feature[0] = ADMIN_SET_FEATURES;
        put32(&mut feature, 40, FEATURE_NUMBER_OF_QUEUES as u32);
        put32(&mut feature, 44, 0);
        admin_submit(&mut controller, &memory, 2, 3, &feature);
        let cqe = memory.get(0x2000 + 2 * 16, 16);
        assert_eq!((read_u16(&cqe, 14) >> 1) & 0xFF, SC_COMMAND_SEQUENCE_ERROR);
    }

    #[test]
    fn number_of_queues_rejects_reserved_ffff_request_before_queue_creation() {
        let (mut controller, memory) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        start(&mut controller);
        let mut feature = [0u8; 64];
        feature[0] = ADMIN_SET_FEATURES;
        put32(&mut feature, 40, FEATURE_NUMBER_OF_QUEUES as u32);
        for (slot, request) in [(0u16, 0x0000_FFFFu32), (1u16, 0xFFFF_0000u32)] {
            put32(&mut feature, 44, request);
            admin_submit(&mut controller, &memory, slot, slot + 1, &feature);
            let cqe = read_completion(&*memory, 0x2000 + u64::from(slot) * 16).unwrap();
            assert_eq!(completion_status(&cqe) >> 1, SC_INVALID_FIELD);
        }
    }

    #[test]
    fn dword_mmio_write_rejects_values_wider_than_register() {
        let (mut controller, _) = controller(Arc::new(TestDisk::new(1024 * 1024, 512, true)));
        assert_eq!(controller.write_mmio(BAR0_INTMS, 4, 1u64 << 32), Err(NvmeError::InvalidAccessWidth));
    }

    #[test]
    fn end_to_end_probe_runs_admin_io_queues_prp_and_raw_backend() {
        let disk = Arc::new(TestDisk::new(1024 * 1024, 512, false));
        disk.fill(0, &[0xD7; 512]);
        let backend: Arc<dyn BlockDevice> = disk;
        let report = probe_block_device_through_nvme(backend).unwrap();
        assert!(report.starts_with("PASS：Guest 物理总线端到端软件验证通过"));
        assert!(report.contains("Guest 物理地址 → PCI 配置空间"));
        assert!(report.contains("NVMe PRP → 共享 GuestRam"));
        assert!(report.contains("读取数据与后端逐字节一致"));
    }
}
