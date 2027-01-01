//! JNI-facing registry for native block-device handles.
//!
//! A handle owns a duplicated descriptor through RawBlockDevice. Registry entries
//! serialize operations and provide explicit backend leases. A handle cannot be
//! closed while a virtual controller holds an Arc lease to the underlying device.

use crate::block_device::{BlockDevice, BlockError, BlockGeometry, RawBlockDevice};
use std::collections::HashMap;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

struct DeviceEntry {
    device: Mutex<Option<Arc<dyn BlockDevice>>>,
}

pub struct DeviceRegistry {
    next_id: AtomicU64,
    devices: Mutex<HashMap<u64, Arc<DeviceEntry>>>,
}

impl Default for DeviceRegistry {
    fn default() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            devices: Mutex::new(HashMap::new()),
        }
    }
}

impl DeviceRegistry {
    pub fn open_raw_fd(&self, fd: RawFd, sector_size: u32) -> Result<(u64, BlockGeometry), BlockError> {
        let device: Arc<dyn BlockDevice> = Arc::new(RawBlockDevice::from_fd(fd, sector_size)?);
        let geometry = device.geometry();
        let id = self.next_id.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            if current > i64::MAX as u64 { None } else { current.checked_add(1) }
        }).map_err(|_| BlockError::HandleExhausted)?;
        if id == 0 {
            return Err(BlockError::HandleExhausted);
        }
        let entry = Arc::new(DeviceEntry { device: Mutex::new(Some(device)) });
        lock_unpoisoned(&self.devices).insert(id, entry);
        Ok((id, geometry))
    }

    pub fn geometry(&self, id: u64) -> Result<BlockGeometry, BlockError> {
        let entry = self.entry(id)?;
        let guard = lock_unpoisoned(&entry.device);
        guard.as_ref().map(|device| device.geometry()).ok_or(BlockError::InvalidHandle)
    }

    pub fn read(&self, id: u64, lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
        let entry = self.entry(id)?;
        let guard = lock_unpoisoned(&entry.device);
        guard.as_ref().ok_or(BlockError::InvalidHandle)?.read_sectors(lba, output)
    }

    pub fn write(&self, id: u64, lba: u64, input: &[u8]) -> Result<(), BlockError> {
        let entry = self.entry(id)?;
        let guard = lock_unpoisoned(&entry.device);
        guard.as_ref().ok_or(BlockError::InvalidHandle)?.write_sectors(lba, input)
    }

    pub fn flush(&self, id: u64) -> Result<(), BlockError> {
        let entry = self.entry(id)?;
        let guard = lock_unpoisoned(&entry.device);
        guard.as_ref().ok_or(BlockError::InvalidHandle)?.flush()
    }

    /// Flushes a writable device before closing. A flush failure leaves the handle
    /// open so callers can report/retry instead of silently discarding dirty data.
    pub fn close(&self, id: u64) -> Result<(), BlockError> {
        let entry = self.entry(id)?;
        {
            let mut guard = lock_unpoisoned(&entry.device);
            let device = guard.as_ref().ok_or(BlockError::InvalidHandle)?;
            if Arc::strong_count(device) > 1 {
                return Err(BlockError::DeviceBusy);
            }
            device.flush()?;
            *guard = None;
        }
        lock_unpoisoned(&self.devices).remove(&id);
        Ok(())
    }

    /// Acquire a shared backend lease for a virtual controller. The handle
    /// cannot be closed while this lease is alive.
    pub fn acquire(&self, id: u64) -> Result<Arc<dyn BlockDevice>, BlockError> {
        let entry = self.entry(id)?;
        let guard = lock_unpoisoned(&entry.device);
        guard.as_ref().cloned().ok_or(BlockError::InvalidHandle)
    }

    fn entry(&self, id: u64) -> Result<Arc<DeviceEntry>, BlockError> {
        lock_unpoisoned(&self.devices).get(&id).cloned().ok_or(BlockError::InvalidHandle)
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

static REGISTRY: OnceLock<DeviceRegistry> = OnceLock::new();

pub fn global_registry() -> &'static DeviceRegistry {
    REGISTRY.get_or_init(DeviceRegistry::default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_disk() -> (std::path::PathBuf, File) {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("jitaravm-registry-{stamp}-{}.img", std::process::id()));
        let file = OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
        file.set_len(8192).unwrap();
        (path, file)
    }

    #[test]
    fn handle_owns_duplicate_and_reads_sectors() {
        let (path, source) = temp_disk();
        let registry = DeviceRegistry::default();
        let (handle, geometry) = registry.open_raw_fd(source.as_raw_fd(), 512).unwrap();
        assert_eq!(geometry.sector_count, 16);
        drop(source);
        let mut sector = [0u8; 512];
        registry.read(handle, 0, &mut sector).unwrap();
        assert_eq!(sector.len(), 512);
        registry.close(handle).unwrap();
        assert_eq!(registry.read(handle, 0, &mut sector), Err(BlockError::InvalidHandle));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn handles_are_isolated_and_close_is_a_barrier() {
        let (path, mut source) = temp_disk();
        source.seek(SeekFrom::Start(0)).unwrap();
        source.write_all(&[0x4A; 512]).unwrap();
        let registry = DeviceRegistry::default();
        let (first, _) = registry.open_raw_fd(source.as_raw_fd(), 512).unwrap();
        let (second, _) = registry.open_raw_fd(source.as_raw_fd(), 512).unwrap();
        assert_ne!(first, second);
        let mut data = [0u8; 512];
        registry.read(first, 0, &mut data).unwrap();
        assert_eq!(data, [0x4A; 512]);
        registry.close(first).unwrap();
        assert!(registry.geometry(first).is_err());
        assert_eq!(registry.geometry(second).unwrap().sector_count, 16);
        registry.close(second).unwrap();
        drop(source);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn active_backend_lease_prevents_handle_close() {
        let (path, source) = temp_disk();
        let registry = DeviceRegistry::default();
        let (handle, _) = registry.open_raw_fd(source.as_raw_fd(), 512).unwrap();
        let lease = registry.acquire(handle).unwrap();
        assert_eq!(registry.close(handle), Err(BlockError::DeviceBusy));
        drop(lease);
        registry.close(handle).unwrap();
        drop(source);
        std::fs::remove_file(path).unwrap();
    }
}
