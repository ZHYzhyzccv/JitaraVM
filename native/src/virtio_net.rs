//! Minimal modern VirtIO-net PCI function (v1 transport).
//!
//! This is the default network device model for JitaraVM. It exposes the
//! standard vendor-specific PCI capabilities, common configuration, notify,
//! ISR and device configuration areas. Split virtqueues use GuestPhysicalMemory
//! only. The default backend is deliberately link-down/offline; an Android
//! user-mode networking backend is a separate integration task.

use crate::gicv3::GicV3;
use crate::nvme::{GuestMemoryError, GuestPhysicalMemory};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub const VIRTIO_NET_BAR0_BASE: u64 = 0xF100_0000;
pub const VIRTIO_NET_BAR0_SIZE: u64 = 0x4000;
pub const VIRTIO_NET_PCI_DEVICE: u8 = 2;
pub const VIRTIO_NET_IRQ: u32 = 48;
pub const VIRTIO_VENDOR_ID: u16 = 0x1AF4;
pub const VIRTIO_NET_DEVICE_ID: u16 = 0x1041; // modern VirtIO network device

const PCI_CAP_VENDOR: u8 = 0x09;
const VIRTIO_PCI_CAP_COMMON: u8 = 1;
const VIRTIO_PCI_CAP_NOTIFY: u8 = 2;
const VIRTIO_PCI_CAP_ISR: u8 = 3;
const VIRTIO_PCI_CAP_DEVICE: u8 = 4;

const COMMON_CFG_OFFSET: u64 = 0x0000;
const NOTIFY_CFG_OFFSET: u64 = 0x1000;
const ISR_CFG_OFFSET: u64 = 0x2000;
const DEVICE_CFG_OFFSET: u64 = 0x3000;
const COMMON_CFG_LEN: usize = 56;
const QUEUE_MAX_SIZE: u16 = 64;
const MAX_CHAIN_SEGMENTS: usize = 16;
const MAX_PACKET_SIZE: usize = 65_536;
const VIRTIO_NET_HDR_LEN: usize = 10;

const F_MAC: u32 = 1 << 5;
const F_STATUS: u32 = 1 << 16;
const F_VERSION_1: u32 = 1;
const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;
const STATUS_FAILED: u8 = 128;
const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;
const DESC_F_INDIRECT: u16 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtioNetError {
    InvalidWidth,
    UnmappedRegister,
    InvalidPciAccess,
    UnsupportedBar,
    FeatureNegotiation,
    InvalidQueue,
    QueueNotReady,
    InvalidDescriptor,
    GuestMemory(GuestMemoryError),
    BackendFailure,
}

impl From<GuestMemoryError> for VirtioNetError {
    fn from(value: GuestMemoryError) -> Self { Self::GuestMemory(value) }
}

pub trait VirtioNetBackend: Send + Sync {
    fn transmit(&self, frame: &[u8]) -> Result<(), VirtioNetError>;
    fn receive(&self) -> Option<Vec<u8>>;
    fn link_up(&self) -> bool;
}

/// Default backend until Android user-mode NAT is integrated. The PCI device
/// remains enumerable, but reports link-down and drops transmitted frames.
pub struct OfflineVirtioNetBackend;
impl VirtioNetBackend for OfflineVirtioNetBackend {
    fn transmit(&self, _frame: &[u8]) -> Result<(), VirtioNetError> { Ok(()) }
    fn receive(&self) -> Option<Vec<u8>> { None }
    fn link_up(&self) -> bool { false }
}

#[derive(Default)]
struct VirtQueue {
    size: u16,
    desc: u64,
    avail: u64,
    used: u64,
    enabled: bool,
    last_avail_idx: u16,
    used_idx: u16,
}

#[derive(Debug, Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

pub struct VirtioNetPciFunction {
    config: [u8; 256],
    command: u16,
    bar_probe: bool,
    driver_features: [u32; 2],
    device_feature_select: u32,
    driver_feature_select: u32,
    device_status: u8,
    queue_select: u16,
    queues: [VirtQueue; 2],
    config_generation: u8,
    isr_status: u8,
    memory: Arc<dyn GuestPhysicalMemory>,
    gic: Option<Arc<Mutex<GicV3>>>,
    backend: Arc<dyn VirtioNetBackend>,
    mac: [u8; 6],
    tx_packets: u64,
    rx_packets: u64,
    dropped_packets: u64,
}

impl VirtioNetPciFunction {
    pub fn new(
        memory: Arc<dyn GuestPhysicalMemory>,
        gic: Option<Arc<Mutex<GicV3>>>,
        backend: Arc<dyn VirtioNetBackend>,
    ) -> Self {
        let mut config = [0u8; 256];
        put_u16(&mut config, 0x00, VIRTIO_VENDOR_ID);
        put_u16(&mut config, 0x02, VIRTIO_NET_DEVICE_ID);
        put_u16(&mut config, 0x04, 0); // command: disabled until guest enables it
        put_u16(&mut config, 0x06, 0x0010); // capabilities list present
        config[0x08] = 1; // revision
        config[0x09] = 0; // programming interface
        config[0x0A] = 0; // Ethernet controller subclass
        config[0x0B] = 0x02; // Network controller base class
        config[0x0E] = 0; // Type-0 header
        config[0x34] = 0x40; // capability list head
        put_u32(&mut config, 0x10, VIRTIO_NET_BAR0_BASE as u32 | 0x4);
        put_u32(&mut config, 0x14, 0);
        config[0x3C] = VIRTIO_NET_IRQ as u8;
        config[0x3D] = 1; // INTA#
        write_virtio_cap(&mut config, 0x40, 0x50, 16, VIRTIO_PCI_CAP_COMMON, 0, COMMON_CFG_OFFSET as u32, COMMON_CFG_LEN as u32);
        write_virtio_cap(&mut config, 0x50, 0x64, 20, VIRTIO_PCI_CAP_NOTIFY, 0, NOTIFY_CFG_OFFSET as u32, 0x1000);
        put_u32(&mut config, 0x60, 4); // notify_off_multiplier
        write_virtio_cap(&mut config, 0x64, 0x74, 16, VIRTIO_PCI_CAP_ISR, 0, ISR_CFG_OFFSET as u32, 1);
        write_virtio_cap(&mut config, 0x74, 0, 16, VIRTIO_PCI_CAP_DEVICE, 0, DEVICE_CFG_OFFSET as u32, 8);
        Self {
            config,
            command: 0,
            bar_probe: false,
            driver_features: [0; 2],
            device_feature_select: 0,
            driver_feature_select: 0,
            device_status: 0,
            queue_select: 0,
            queues: [VirtQueue::default(), VirtQueue::default()],
            config_generation: 0,
            isr_status: 0,
            memory,
            gic,
            backend,
            mac: [0x02, 0x4A, 0x49, 0x54, 0x41, 0x01],
            tx_packets: 0,
            rx_packets: 0,
            dropped_packets: 0,
        }
    }

    pub fn bar0_base(&self) -> u64 { VIRTIO_NET_BAR0_BASE }
    pub fn bar0_size(&self) -> u64 { VIRTIO_NET_BAR0_SIZE }
    pub fn link_up(&self) -> bool { self.backend.link_up() }
    pub fn tx_packets(&self) -> u64 { self.tx_packets }
    pub fn rx_packets(&self) -> u64 { self.rx_packets }
    pub fn dropped_packets(&self) -> u64 { self.dropped_packets }

    pub fn read_config(&self, register: u16, width: u8) -> Result<u32, VirtioNetError> {
        if !matches!(width, 1 | 2 | 4) || register as usize + width as usize > self.config.len() {
            return Err(VirtioNetError::InvalidPciAccess);
        }
        if (register == 0x10 || register == 0x14) && width == 4 && self.bar_probe {
            return Ok(if register == 0x10 { (!(VIRTIO_NET_BAR0_SIZE as u32 - 1)) | 0x4 } else { 0 });
        }
        let mut value = 0u32;
        for index in 0..width as usize {
            let byte = if register as usize + index == 0x04 {
                (self.command & 0xFF) as u8
            } else if register as usize + index == 0x05 {
                (self.command >> 8) as u8
            } else {
                self.config[register as usize + index]
            };
            value |= u32::from(byte) << (index * 8);
        }
        Ok(value)
    }

    pub fn write_config(&mut self, register: u16, width: u8, value: u32) -> Result<(), VirtioNetError> {
        if !matches!(width, 1 | 2 | 4) || register as usize + width as usize > self.config.len() {
            return Err(VirtioNetError::InvalidPciAccess);
        }
        if register == 0x10 && width == 4 && value == u32::MAX { self.bar_probe = true; return Ok(()); }
        if register == 0x10 && width == 4 {
            self.bar_probe = false;
            let requested = u64::from(value & !0xF);
            if requested != VIRTIO_NET_BAR0_BASE { return Err(VirtioNetError::UnsupportedBar); }
            put_u32(&mut self.config, 0x10, (VIRTIO_NET_BAR0_BASE as u32) as u32 | 0x4);
            return Ok(());
        }
        if register == 0x14 && width == 4 {
            if value != 0 { return Err(VirtioNetError::UnsupportedBar); }
            put_u32(&mut self.config, 0x14, 0);
            return Ok(());
        }
        if register == 0x04 && width == 2 {
            self.command = (value as u16) & 0x0006; // Memory Space + Bus Master only.
            put_u16(&mut self.config, 0x04, self.command);
            return Ok(());
        }
        // Other writable PCI config fields are not implemented in this model.
        Ok(())
    }

    pub fn handles_mmio(&self, address: u64, length: usize) -> bool {
        if length == 0 { return false; }
        let Some(end) = address.checked_add(length as u64) else { return false; };
        let bar_end = VIRTIO_NET_BAR0_BASE + VIRTIO_NET_BAR0_SIZE;
        address >= VIRTIO_NET_BAR0_BASE && end <= bar_end
    }

    pub fn overlaps_mmio(&self, address: u64, length: usize) -> bool {
        if length == 0 { return false; }
        let Some(end) = address.checked_add(length as u64) else { return true; };
        address < VIRTIO_NET_BAR0_BASE + VIRTIO_NET_BAR0_SIZE && VIRTIO_NET_BAR0_BASE < end
    }

    pub fn read_bar0(&mut self, address: u64, width: u8) -> Result<u64, VirtioNetError> {
        if !matches!(width, 1 | 2 | 4 | 8) || address % u64::from(width) != 0 || !self.handles_mmio(address, width as usize) {
            return Err(VirtioNetError::InvalidWidth);
        }
        if self.command & 0x2 == 0 { return Ok(0); }
        let offset = address - VIRTIO_NET_BAR0_BASE;
        match offset {
            0x0000..=0x0037 => self.read_common(offset as usize, width),
            0x2000 if width == 1 => {
                let value = self.isr_status;
                self.isr_status = 0;
                self.update_interrupt_line();
                Ok(value as u64)
            }
            0x3000..=0x3007 => self.read_device_config((offset - DEVICE_CFG_OFFSET) as usize, width),
            0x1000..=0x100F => Ok(0), // notify region is write-only
            _ => Err(VirtioNetError::UnmappedRegister),
        }
    }

    pub fn write_bar0(&mut self, address: u64, width: u8, value: u64) -> Result<(), VirtioNetError> {
        if !matches!(width, 1 | 2 | 4 | 8) || address % u64::from(width) != 0 || !self.handles_mmio(address, width as usize) {
            return Err(VirtioNetError::InvalidWidth);
        }
        if self.command & 0x2 == 0 || self.command & 0x4 == 0 { return Err(VirtioNetError::QueueNotReady); }
        let offset = address - VIRTIO_NET_BAR0_BASE;
        match offset {
            0x0000..=0x0037 => self.write_common(offset as usize, width, value),
            0x1000..=0x100F if width == 4 => {
                let queue = ((offset - NOTIFY_CFG_OFFSET) / 4) as usize;
                if queue >= self.queues.len() { return Err(VirtioNetError::InvalidQueue); }
                self.process_queue(queue)
            }
            0x3000..=0x3007 => Err(VirtioNetError::InvalidWidth), // MAC/status are device-owned.
            _ => Err(VirtioNetError::UnmappedRegister),
        }
    }

    fn read_common(&mut self, offset: usize, width: u8) -> Result<u64, VirtioNetError> {
        if offset + width as usize > COMMON_CFG_LEN { return Err(VirtioNetError::UnmappedRegister); }
        let mut bytes = [0u8; COMMON_CFG_LEN];
        put_u32(&mut bytes, 0, self.device_feature_select);
        put_u32(&mut bytes, 4, self.device_features(self.device_feature_select));
        put_u32(&mut bytes, 8, self.driver_feature_select);
        put_u32(&mut bytes, 12, self.driver_features[self.driver_feature_select.min(1) as usize]);
        put_u16(&mut bytes, 16, u16::MAX); // no MSI-X vector table
        put_u16(&mut bytes, 18, 2); // RX queue 0 + TX queue 1
        bytes[20] = self.device_status;
        bytes[21] = self.config_generation;
        put_u16(&mut bytes, 22, self.queue_select);
        if let Some(queue) = self.queues.get(self.queue_select as usize) {
            put_u16(&mut bytes, 24, queue.size);
            put_u16(&mut bytes, 26, u16::MAX);
            put_u16(&mut bytes, 28, queue.enabled as u16);
            put_u16(&mut bytes, 30, self.queue_select);
            put_u64(&mut bytes, 32, queue.desc);
            put_u64(&mut bytes, 40, queue.avail);
            put_u64(&mut bytes, 48, queue.used);
        }
        Ok(read_le(&bytes, offset, width))
    }

    fn write_common(&mut self, offset: usize, width: u8, value: u64) -> Result<(), VirtioNetError> {
        match (offset, width) {
            (0, 4) => self.device_feature_select = value as u32,
            (8, 4) => self.driver_feature_select = value as u32,
            (12, 4) => {
                if self.device_status & STATUS_FEATURES_OK != 0 || self.driver_feature_select > 1 {
                    return Err(VirtioNetError::FeatureNegotiation);
                }
                self.driver_features[self.driver_feature_select as usize] = value as u32;
            }
            (20, 1) => self.write_device_status(value as u8)?,
            (22, 2) => {
                if value > 1 { return Err(VirtioNetError::InvalidQueue); }
                self.queue_select = value as u16;
            }
            (24, 2) => {
                let queue = &mut self.queues[self.queue_select as usize];
                let size = value as u16;
                if queue.enabled || size == 0 || size > QUEUE_MAX_SIZE || !size.is_power_of_two() {
                    return Err(VirtioNetError::InvalidQueue);
                }
                queue.size = size;
            }
            (28, 2) => {
                let index = self.queue_select as usize;
                if value == 0 { self.queues[index].enabled = false; }
                else if value == 1 { self.enable_queue(index)?; }
                else { return Err(VirtioNetError::InvalidQueue); }
            }
            (32, 8) => self.queues[self.queue_select as usize].desc = value,
            (40, 8) => self.queues[self.queue_select as usize].avail = value,
            (48, 8) => self.queues[self.queue_select as usize].used = value,
            _ => return Err(VirtioNetError::InvalidWidth),
        }
        Ok(())
    }

    fn write_device_status(&mut self, status: u8) -> Result<(), VirtioNetError> {
        if status == 0 {
            self.device_status = 0;
            self.driver_features = [0; 2];
            self.queues = [VirtQueue::default(), VirtQueue::default()];
            self.isr_status = 0;
            self.update_interrupt_line();
            self.device_feature_select = 0;
            self.driver_feature_select = 0;
            self.config_generation = self.config_generation.wrapping_add(1);
            return Ok(());
        }
        if status & self.device_status != self.device_status { return Err(VirtioNetError::FeatureNegotiation); }
        if status & STATUS_FEATURES_OK != 0 {
            let supported_low = F_MAC | F_STATUS;
            let supported_high = F_VERSION_1;
            if status & STATUS_DRIVER == 0
                || self.driver_features[0] & !supported_low != 0
                || self.driver_features[1] & !supported_high != 0
                || self.driver_features[1] & F_VERSION_1 == 0
            {
                self.device_status = (status & !STATUS_FEATURES_OK) | STATUS_FAILED;
                return Err(VirtioNetError::FeatureNegotiation);
            }
        }
        if status & STATUS_DRIVER_OK != 0 {
            if status & STATUS_FEATURES_OK == 0 || self.queues.iter().any(|queue| !queue.enabled) {
                self.device_status = status | STATUS_FAILED;
                return Err(VirtioNetError::QueueNotReady);
            }
        }
        self.device_status = status;
        Ok(())
    }

    fn device_features(&self, select: u32) -> u32 {
        match select { 0 => F_MAC | F_STATUS, 1 => F_VERSION_1, _ => 0 }
    }

    fn enable_queue(&mut self, index: usize) -> Result<(), VirtioNetError> {
        if self.device_status & STATUS_FEATURES_OK == 0 { return Err(VirtioNetError::FeatureNegotiation); }
        let queue = &self.queues[index];
        let size = queue.size as usize;
        let desc_len = size.checked_mul(16).ok_or(VirtioNetError::InvalidQueue)?;
        let avail_len = 4usize.checked_add(size.checked_mul(2).ok_or(VirtioNetError::InvalidQueue)?).and_then(|n| n.checked_add(2)).ok_or(VirtioNetError::InvalidQueue)?;
        let used_len = 4usize.checked_add(size.checked_mul(8).ok_or(VirtioNetError::InvalidQueue)?).and_then(|n| n.checked_add(2)).ok_or(VirtioNetError::InvalidQueue)?;
        if queue.desc & 0xF != 0 || queue.avail & 0x1 != 0 || queue.used & 0x3 != 0
            || queue.desc == 0 || queue.avail == 0 || queue.used == 0
        { return Err(VirtioNetError::InvalidQueue); }
        self.memory.validate_range(queue.desc, desc_len)?;
        self.memory.validate_range(queue.avail, avail_len)?;
        self.memory.validate_range(queue.used, used_len)?;
        if ranges_overlap(queue.desc, desc_len, queue.avail, avail_len)
            || ranges_overlap(queue.desc, desc_len, queue.used, used_len)
            || ranges_overlap(queue.avail, avail_len, queue.used, used_len)
        { return Err(VirtioNetError::InvalidQueue); }
        for (other_index, other) in self.queues.iter().enumerate() {
            if other_index == index || !other.enabled { continue; }
            let other_size = other.size as usize;
            let other_desc_len = other_size.checked_mul(16).ok_or(VirtioNetError::InvalidQueue)?;
            let other_avail_len = 6usize.checked_add(other_size.checked_mul(2).ok_or(VirtioNetError::InvalidQueue)?).ok_or(VirtioNetError::InvalidQueue)?;
            let other_used_len = 6usize.checked_add(other_size.checked_mul(8).ok_or(VirtioNetError::InvalidQueue)?).ok_or(VirtioNetError::InvalidQueue)?;
            if ranges_overlap(queue.desc, desc_len, other.desc, other_desc_len)
                || ranges_overlap(queue.desc, desc_len, other.avail, other_avail_len)
                || ranges_overlap(queue.desc, desc_len, other.used, other_used_len)
                || ranges_overlap(queue.avail, avail_len, other.desc, other_desc_len)
                || ranges_overlap(queue.avail, avail_len, other.avail, other_avail_len)
                || ranges_overlap(queue.avail, avail_len, other.used, other_used_len)
                || ranges_overlap(queue.used, used_len, other.desc, other_desc_len)
                || ranges_overlap(queue.used, used_len, other.avail, other_avail_len)
                || ranges_overlap(queue.used, used_len, other.used, other_used_len)
            { return Err(VirtioNetError::InvalidQueue); }
        }
        let queue = &mut self.queues[index];
        queue.enabled = true;
        queue.last_avail_idx = 0;
        queue.used_idx = 0;
        Ok(())
    }

    fn read_descriptor(&self, queue: &VirtQueue, index: u16) -> Result<Descriptor, VirtioNetError> {
        if index >= queue.size { return Err(VirtioNetError::InvalidDescriptor); }
        let address = queue.desc.checked_add(u64::from(index) * 16).ok_or(VirtioNetError::InvalidDescriptor)?;
        let mut bytes = [0u8; 16];
        self.memory.read(address, &mut bytes)?;
        Ok(Descriptor {
            address: get_u64(&bytes, 0),
            length: get_u32(&bytes, 8),
            flags: get_u16(&bytes, 12),
            next: get_u16(&bytes, 14),
        })
    }

    fn read_chain(&self, queue: &VirtQueue, head: u16) -> Result<Vec<Descriptor>, VirtioNetError> {
        let mut chain = Vec::new();
        let mut seen = [false; QUEUE_MAX_SIZE as usize];
        let mut current = head;
        loop {
            if chain.len() >= MAX_CHAIN_SEGMENTS || current >= queue.size || seen[current as usize] {
                return Err(VirtioNetError::InvalidDescriptor);
            }
            seen[current as usize] = true;
            let descriptor = self.read_descriptor(queue, current)?;
            if descriptor.flags & DESC_F_INDIRECT != 0 || descriptor.flags & !(DESC_F_NEXT | DESC_F_WRITE) != 0 {
                return Err(VirtioNetError::InvalidDescriptor);
            }
            if descriptor.length as usize > MAX_PACKET_SIZE { return Err(VirtioNetError::InvalidDescriptor); }
            self.memory.validate_range(descriptor.address, descriptor.length as usize)?;
            chain.push(descriptor);
            if descriptor.flags & DESC_F_NEXT == 0 { break; }
            current = descriptor.next;
        }
        Ok(chain)
    }

    fn process_queue(&mut self, index: usize) -> Result<(), VirtioNetError> {
        if self.device_status & STATUS_DRIVER_OK == 0 || !self.queues[index].enabled {
            return Err(VirtioNetError::QueueNotReady);
        }
        let mut completed = false;
        let mut processed = 0usize;
        while processed < self.queues[index].size as usize {
            let queue = &self.queues[index];
            let mut idx_bytes = [0u8; 2];
            self.memory.read(queue.avail + 2, &mut idx_bytes)?;
            let avail_idx = u16::from_le_bytes(idx_bytes);
            let pending = avail_idx.wrapping_sub(queue.last_avail_idx);
            if pending == 0 { break; }
            if pending > queue.size { return Err(VirtioNetError::InvalidQueue); }
            let ring_pos = queue.last_avail_idx % queue.size;
            let mut head_bytes = [0u8; 2];
            self.memory.read(queue.avail + 4 + u64::from(ring_pos) * 2, &mut head_bytes)?;
            let head = u16::from_le_bytes(head_bytes);
            let chain = self.read_chain(queue, head)?;
            if index == 1 {
                let mut frame = Vec::new();
                for descriptor in &chain {
                    if descriptor.flags & DESC_F_WRITE != 0 { return Err(VirtioNetError::InvalidDescriptor); }
                    if frame.len().checked_add(descriptor.length as usize).filter(|n| *n <= MAX_PACKET_SIZE + VIRTIO_NET_HDR_LEN).is_none() {
                        return Err(VirtioNetError::InvalidDescriptor);
                    }
                    let old_len = frame.len();
                    frame.resize(old_len + descriptor.length as usize, 0);
                    self.memory.read(descriptor.address, &mut frame[old_len..])?;
                }
                if frame.len() < VIRTIO_NET_HDR_LEN { return Err(VirtioNetError::InvalidDescriptor); }
                // No checksum/segmentation offload features are negotiated, so
                // every byte in the base virtio_net_hdr must be zero.
                if frame[..VIRTIO_NET_HDR_LEN].iter().any(|byte| *byte != 0) {
                    return Err(VirtioNetError::InvalidDescriptor);
                }
                self.backend.transmit(&frame[VIRTIO_NET_HDR_LEN..])?;
                self.tx_packets = self.tx_packets.saturating_add(1);
                self.dropped_packets = self.dropped_packets.saturating_add((!self.backend.link_up()) as u64);
                self.complete_used(index, head, 0)?;
            } else {
                if chain.iter().any(|descriptor| descriptor.flags & DESC_F_WRITE == 0) {
                    return Err(VirtioNetError::InvalidDescriptor);
                }
                let capacity = chain.iter().try_fold(0usize, |sum, descriptor| {
                    sum.checked_add(descriptor.length as usize).ok_or(VirtioNetError::InvalidDescriptor)
                })?;
                let Some(packet) = self.backend.receive() else { break; };
                if packet.len() > MAX_PACKET_SIZE || capacity < VIRTIO_NET_HDR_LEN + packet.len() {
                    return Err(VirtioNetError::InvalidDescriptor);
                }
                let mut bytes = vec![0u8; VIRTIO_NET_HDR_LEN];
                bytes.extend_from_slice(&packet);
                let mut cursor = 0usize;
                for descriptor in &chain {
                    let count = (descriptor.length as usize).min(bytes.len().saturating_sub(cursor));
                    if count > 0 {
                        self.memory.write(descriptor.address, &bytes[cursor..cursor + count])?;
                        cursor += count;
                    }
                }
                if cursor != bytes.len() { return Err(VirtioNetError::InvalidDescriptor); }
                self.rx_packets = self.rx_packets.saturating_add(1);
                self.complete_used(index, head, bytes.len() as u32)?;
            }
            self.queues[index].last_avail_idx = self.queues[index].last_avail_idx.wrapping_add(1);
            processed += 1;
            completed = true;
        }
        if completed { self.raise_interrupt(1); }
        Ok(())
    }

    fn complete_used(&mut self, queue_index: usize, head: u16, length: u32) -> Result<(), VirtioNetError> {
        let queue = &mut self.queues[queue_index];
        let slot = queue.used_idx % queue.size;
        let entry_address = queue.used.checked_add(4 + u64::from(slot) * 8).ok_or(VirtioNetError::InvalidQueue)?;
        let mut entry = [0u8; 8];
        put_u32(&mut entry, 0, u32::from(head));
        put_u32(&mut entry, 4, length);
        self.memory.write(entry_address, &entry)?;
        queue.used_idx = queue.used_idx.wrapping_add(1);
        self.memory.write(queue.used + 2, &queue.used_idx.to_le_bytes())?;
        Ok(())
    }

    fn raise_interrupt(&mut self, bits: u8) {
        self.isr_status |= bits;
        self.update_interrupt_line();
    }

    fn update_interrupt_line(&mut self) {
        if let Some(gic) = &self.gic {
            let mut controller = gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            // VirtIO PCI INTx is level-held until the guest reads the ISR.
            let _ = controller.set_spi_line(VIRTIO_NET_IRQ, self.isr_status != 0);
        }
    }

    fn read_device_config(&self, offset: usize, width: u8) -> Result<u64, VirtioNetError> {
        let mut bytes = [0u8; 8];
        bytes[..6].copy_from_slice(&self.mac);
        put_u16(&mut bytes, 6, if self.backend.link_up() { 1 } else { 0 });
        if offset + width as usize > bytes.len() { return Err(VirtioNetError::UnmappedRegister); }
        Ok(read_le(&bytes, offset, width))
    }
}

fn write_virtio_cap(config: &mut [u8; 256], at: usize, next: u8, cap_len: u8, cfg_type: u8, bar: u8, offset: u32, length: u32) {
    config[at] = PCI_CAP_VENDOR;
    config[at + 1] = next;
    config[at + 2] = cap_len;
    config[at + 3] = cfg_type;
    config[at + 4] = bar;
    config[at + 5] = 0xFF; // no MSI-X vector assigned / MSI-X not implemented
    put_u32(config, at + 8, offset);
    put_u32(config, at + 12, length);
}

fn ranges_overlap(a: u64, a_len: usize, b: u64, b_len: usize) -> bool {
    let Some(a_end) = a.checked_add(a_len as u64) else { return true; };
    let Some(b_end) = b.checked_add(b_len as u64) else { return true; };
    a < b_end && b < a_end
}

fn read_le(bytes: &[u8], offset: usize, width: u8) -> u64 {
    let mut value = 0u64;
    for index in 0..width as usize { value |= u64::from(bytes[offset + index]) << (index * 8); }
    value
}
fn get_u16(bytes: &[u8], offset: usize) -> u16 { u16::from_le_bytes([bytes[offset], bytes[offset + 1]]) }
fn get_u32(bytes: &[u8], offset: usize) -> u32 { u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) }
fn get_u64(bytes: &[u8], offset: usize) -> u64 { u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap()) }
fn put_u16(bytes: &mut [u8], offset: usize, value: u16) { bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes()); }
fn put_u32(bytes: &mut [u8], offset: usize, value: u32) { bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes()); }
fn put_u64(bytes: &mut [u8], offset: usize, value: u64) { bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes()); }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::GuestRam;

    struct LoopbackBackend(Mutex<VecDeque<Vec<u8>>>);
    impl LoopbackBackend { fn new() -> Self { Self(Mutex::new(VecDeque::new())) } }
    impl VirtioNetBackend for LoopbackBackend {
        fn transmit(&self, frame: &[u8]) -> Result<(), VirtioNetError> {
            self.0.lock().unwrap().push_back(frame.to_vec()); Ok(())
        }
        fn receive(&self) -> Option<Vec<u8>> { self.0.lock().unwrap().pop_front() }
        fn link_up(&self) -> bool { true }
    }

    fn device() -> (VirtioNetPciFunction, Arc<GuestRam>, Arc<LoopbackBackend>) {
        let ram = Arc::new(GuestRam::new(0, 0x20_000).unwrap());
        let backend = Arc::new(LoopbackBackend::new());
        let device = VirtioNetPciFunction::new(ram.clone(), None, backend.clone());
        (device, ram, backend)
    }

    fn pci_enable(device: &mut VirtioNetPciFunction) {
        device.write_config(0x04, 2, 0x0006).unwrap();
    }

    fn negotiate(device: &mut VirtioNetPciFunction) {
        device.write_bar0(VIRTIO_NET_BAR0_BASE, 4, 0).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 8, 4, 0).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 12, 4, F_MAC | F_STATUS).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 8, 4, 1).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 12, 4, F_VERSION_1).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 20, 1, (STATUS_ACKNOWLEDGE | STATUS_DRIVER) as u64).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 20, 1, (STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK) as u64).unwrap();
    }

    fn configure_queue(device: &mut VirtioNetPciFunction, ram: &GuestRam, index: u16, desc: u64, avail: u64, used: u64) {
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 22, 2, index as u64).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 24, 2, 8).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 32, 8, desc).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 40, 8, avail).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 48, 8, used).unwrap();
        let _ = ram;
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 28, 2, 1).unwrap();
    }

    #[test]
    fn pci_identity_reports_modern_virtio_network_class_and_capability_list() {
        let (device, _, _) = device();
        assert_eq!(device.read_config(0, 4).unwrap(), (u32::from(VIRTIO_NET_DEVICE_ID) << 16) | u32::from(VIRTIO_VENDOR_ID));
        assert_eq!(device.read_config(8, 4).unwrap() >> 24, 0x02);
        assert_eq!(device.read_config(0x34, 1).unwrap(), 0x40);
        assert_eq!(device.read_config(0x40, 4).unwrap() & 0xFF, PCI_CAP_VENDOR as u32);
    }

    #[test]
    fn pci_bar_is_fixed_64_bit_and_probe_reports_16k_size() {
        let (mut device, _, _) = device();
        device.write_config(0x10, 4, u32::MAX).unwrap();
        assert_eq!(device.read_config(0x10, 4).unwrap(), (!(VIRTIO_NET_BAR0_SIZE as u32 - 1)) | 0x4);
        device.write_config(0x10, 4, VIRTIO_NET_BAR0_BASE as u32 | 0x4).unwrap();
        device.write_config(0x14, 4, 0).unwrap();
    }

    #[test]
    fn feature_negotiation_requires_virtio_version_1() {
        let (mut device, _, _) = device();
        pci_enable(&mut device);
        device.write_bar0(VIRTIO_NET_BAR0_BASE, 4, 0).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 8, 4, 0).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 12, 4, F_MAC).unwrap();
        assert_eq!(device.write_bar0(VIRTIO_NET_BAR0_BASE + 20, 1, 0x0B), Err(VirtioNetError::FeatureNegotiation));
        assert_ne!(device.device_status & STATUS_FAILED, 0);
    }

    #[test]
    fn queue_enable_rejects_unaligned_and_overlapping_guest_rings() {
        let (mut device, _, _) = device();
        pci_enable(&mut device);
        negotiate(&mut device);
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 22, 2, 0).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 24, 2, 8).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 32, 8, 0x1000).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 40, 8, 0x1070).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 48, 8, 0x1100).unwrap();
        assert_eq!(device.write_bar0(VIRTIO_NET_BAR0_BASE + 28, 2, 1), Err(VirtioNetError::InvalidQueue));
    }

    #[test]
    fn tx_rejects_unnegotiated_header_offload_fields() {
        let (mut device, ram, _) = device();
        pci_enable(&mut device);
        negotiate(&mut device);
        configure_queue(&mut device, &ram, 1, 0x1000, 0x1200, 0x1400);
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 22, 2, 0).unwrap();
        configure_queue(&mut device, &ram, 0, 0x1800, 0x1A00, 0x1C00);
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 20, 1, 0x0F).unwrap();

        let mut descriptor = [0u8; 16];
        put_u64(&mut descriptor, 0, 0x2000);
        put_u32(&mut descriptor, 8, 23);
        ram.write_bytes(0x1000, &descriptor).unwrap();
        let mut frame = [0u8; 23];
        frame[2] = 0x10; // hdr_len without checksum/segmentation features.
        frame[10..].copy_from_slice(b"JITARA-NET-01");
        ram.write_bytes(0x2000, &frame).unwrap();
        let mut avail = [0u8; 8];
        put_u16(&mut avail, 2, 1);
        put_u16(&mut avail, 4, 0);
        ram.write_bytes(0x1200, &avail).unwrap();
        assert_eq!(device.write_bar0(VIRTIO_NET_BAR0_BASE + NOTIFY_CFG_OFFSET + 4, 4, 1), Err(VirtioNetError::InvalidDescriptor));
    }

    #[test]
    fn isr_read_deasserts_level_triggered_gic_spi() {
        use crate::gicv3::{GICD_CTLR, GICD_ISENABLER, ICC_IGRPEN1_EL1};
        let ram = Arc::new(GuestRam::new(0, 0x4000).unwrap());
        let gic = Arc::new(Mutex::new(GicV3::new()));
        {
            let mut controller = gic.lock().unwrap();
            controller.write_distributor(GICD_CTLR, 4, 2).unwrap();
            controller.write_distributor(GICD_ISENABLER + 4, 4, 1 << (VIRTIO_NET_IRQ - 32)).unwrap();
            controller.write_sysreg(ICC_IGRPEN1_EL1, 1);
        }
        let mut device = VirtioNetPciFunction::new(ram, Some(gic.clone()), Arc::new(OfflineVirtioNetBackend));
        pci_enable(&mut device);
        device.raise_interrupt(1);
        assert!(gic.lock().unwrap().has_pending());
        let isr = device.read_bar0(VIRTIO_NET_BAR0_BASE + ISR_CFG_OFFSET, 1).unwrap();
        assert_eq!(isr, 1);
        assert!(!gic.lock().unwrap().has_pending());
    }

    #[test]
    fn offline_backend_is_default_and_reports_link_down() {
        let ram = Arc::new(GuestRam::new(0, 0x4000).unwrap());
        let device = VirtioNetPciFunction::new(ram, None, Arc::new(OfflineVirtioNetBackend));
        assert!(!device.link_up());
        assert_eq!(device.dropped_packets(), 0);
    }

    #[test]
    fn transmit_queue_reads_guest_descriptors_and_completes_used_ring() {
        let (mut device, ram, _) = device();
        pci_enable(&mut device);
        negotiate(&mut device);
        configure_queue(&mut device, &ram, 1, 0x1000, 0x1200, 0x1400);
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 22, 2, 0).unwrap();
        configure_queue(&mut device, &ram, 0, 0x1800, 0x1A00, 0x1C00);
        device.write_bar0(VIRTIO_NET_BAR0_BASE + 20, 1, 0x0F).unwrap();
        let mut descriptor = [0u8; 16];
        put_u64(&mut descriptor, 0, 0x2000);
        put_u32(&mut descriptor, 8, 24);
        ram.write_bytes(0x1000, &descriptor).unwrap();
        let mut avail = [0u8; 8];
        put_u16(&mut avail, 2, 1);
        put_u16(&mut avail, 4, 0);
        ram.write_bytes(0x1200, &avail).unwrap();
        let mut frame = [0u8; 23];
        frame[10..].copy_from_slice(b"JITARA-NET-01");
        ram.write_bytes(0x2000, &frame).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + NOTIFY_CFG_OFFSET + 4, 4, 1).unwrap();
        assert_eq!(device.tx_packets(), 1);
        let mut used_idx = [0u8; 2];
        ram.read_bytes(0x1402, &mut used_idx).unwrap();
        assert_eq!(u16::from_le_bytes(used_idx), 1);
        assert_eq!(device.isr_status & 1, 1);

        // The loopback backend feeds the transmitted frame into RX queue 0.
        let mut rx_descriptor = [0u8; 16];
        put_u64(&mut rx_descriptor, 0, 0x3000);
        put_u32(&mut rx_descriptor, 8, 512);
        put_u16(&mut rx_descriptor, 12, DESC_F_WRITE);
        ram.write_bytes(0x1800, &rx_descriptor).unwrap();
        let mut rx_avail = [0u8; 8];
        put_u16(&mut rx_avail, 2, 1);
        put_u16(&mut rx_avail, 4, 0);
        ram.write_bytes(0x1A00, &rx_avail).unwrap();
        device.write_bar0(VIRTIO_NET_BAR0_BASE + NOTIFY_CFG_OFFSET, 4, 0).unwrap();
        let mut received = [0u8; 23];
        ram.read_bytes(0x3000, &mut received).unwrap();
        assert_eq!(&received[10..], b"JITARA-NET-01");
        assert_eq!(device.rx_packets(), 1);
    }
}
