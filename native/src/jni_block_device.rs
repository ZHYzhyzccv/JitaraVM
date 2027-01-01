//! JNI adapter that exposes DiskDepot's Kotlin `VirtualBlockDevice` directly to
//! the Rust guest NVMe `BlockDevice` contract.
//!
//! The adapter retains a Java global reference for the duration of a native
//! probe/session and invokes the format adapter's positioned read/write methods
//! (`readAt`, `writeAt`, `flush`). This allows RAW, QCOW2 and JournalOverlay to
//! share the exact same guest NVMe path. The Kotlin owner remains responsible
//! for closing the underlying block device after the native call/session ends.

use crate::block_device::{BlockDevice, BlockError, BlockGeometry};
use jni::objects::{GlobalRef, JByteArray, JObject, JValue};
use jni::sys::{jint, jlong};
use jni::{JNIEnv, JavaVM};
use std::sync::Mutex;

const MAX_JNI_IO_BYTES: usize = 1024 * 1024;

pub struct JniVirtualBlockDevice {
    vm: JavaVM,
    object: GlobalRef,
    geometry: BlockGeometry,
    io_lock: Mutex<()>,
}

impl JniVirtualBlockDevice {
    /// Borrow a Kotlin `VirtualBlockDevice` for the lifetime of this native
    /// adapter. The global reference protects the Java object while Rust calls
    /// into it, but `Drop` intentionally does not invoke `close()`; Kotlin's
    /// `use {}` scope owns and closes the original object exactly once.
    pub fn from_java(env: &mut JNIEnv<'_>, object: JObject<'_>) -> Result<Self, String> {
        if object.is_null() {
            return Err("VirtualBlockDevice 参数为空".to_string());
        }
        let vm = env.get_java_vm().map_err(|error| format!("获取 JavaVM 失败：{error}"))?;
        let capacity = env.call_method(&object, "getCapacityBytes", "()J", &[])
            .and_then(|value| value.j())
            .map_err(|error| {
                clear_pending_exception(env);
                format!("读取 VirtualBlockDevice.capacityBytes 失败：{error}")
            })?;
        let sector_size = env.call_method(&object, "getLogicalSectorSize", "()I", &[])
            .and_then(|value| value.i())
            .map_err(|error| {
                clear_pending_exception(env);
                format!("读取 VirtualBlockDevice.logicalSectorSize 失败：{error}")
            })?;
        let writable = env.call_method(&object, "getWritable", "()Z", &[])
            .and_then(|value| value.z())
            .map_err(|error| {
                clear_pending_exception(env);
                format!("读取 VirtualBlockDevice.writable 失败：{error}")
            })?;
        let geometry = validate_geometry(capacity, sector_size, writable)
            .map_err(|error| format!("DiskDepot 块设备几何信息无效：{error}"))?;
        let object = env.new_global_ref(object)
            .map_err(|error| {
                clear_pending_exception(env);
                format!("保留 DiskDepot 块设备引用失败：{error}")
            })?;
        Ok(Self { vm, object, geometry, io_lock: Mutex::new(()) })
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), BlockError> {
        if output.is_empty() { return Err(BlockError::EmptyBuffer); }
        if output.len() > MAX_JNI_IO_BYTES || output.len() > jint::MAX as usize {
            return Err(BlockError::OutOfRange);
        }
        let _lock = self.io_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut env = self.vm.attach_current_thread().map_err(|_| BlockError::ReadFailed(libc::EIO))?;
        let initial = vec![0u8; output.len()];
        let array = env.byte_array_from_slice(&initial).map_err(|_| {
            clear_pending_exception(&mut env);
            BlockError::ReadFailed(libc::ENOMEM)
        })?;
        let array_object = JObject::from(array);
        let call = env.call_method(
            self.object.as_obj(),
            "readAt",
            "(J[BII)I",
            &[
                JValue::Long(offset as jlong),
                JValue::Object(&array_object),
                JValue::Int(0),
                JValue::Int(output.len() as jint),
            ],
        ).and_then(|value| value.i());
        let count = match call {
            Ok(count) => count,
            Err(_) => {
                clear_pending_exception(&mut env);
                return Err(BlockError::ReadFailed(libc::EIO));
            }
        };
        if count < 0 || count as usize != output.len() {
            return Err(BlockError::UnexpectedEof);
        }
        let array = JByteArray::from(array_object);
        let bytes = env.convert_byte_array(array).map_err(|_| {
            clear_pending_exception(&mut env);
            BlockError::ReadFailed(libc::EIO)
        })?;
        if bytes.len() != output.len() { return Err(BlockError::UnexpectedEof); }
        output.copy_from_slice(&bytes);
        Ok(())
    }

    fn write_at(&self, offset: u64, input: &[u8]) -> Result<(), BlockError> {
        if !self.geometry.writable { return Err(BlockError::ReadOnly); }
        if input.is_empty() { return Err(BlockError::EmptyBuffer); }
        if input.len() > MAX_JNI_IO_BYTES || input.len() > jint::MAX as usize {
            return Err(BlockError::OutOfRange);
        }
        let _lock = self.io_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut env = self.vm.attach_current_thread().map_err(|_| BlockError::WriteFailed(libc::EIO))?;
        let array = env.byte_array_from_slice(input).map_err(|_| {
            clear_pending_exception(&mut env);
            BlockError::WriteFailed(libc::ENOMEM)
        })?;
        let array_object = JObject::from(array);
        if env.call_method(
            self.object.as_obj(),
            "writeAt",
            "(J[BII)V",
            &[
                JValue::Long(offset as jlong),
                JValue::Object(&array_object),
                JValue::Int(0),
                JValue::Int(input.len() as jint),
            ],
        ).is_err() {
            clear_pending_exception(&mut env);
            return Err(BlockError::WriteFailed(libc::EIO));
        }
        Ok(())
    }

    fn checked_range(&self, lba: u64, length: usize) -> Result<u64, BlockError> {
        checked_range(self.geometry, lba, length)
    }
}

impl BlockDevice for JniVirtualBlockDevice {
    fn geometry(&self) -> BlockGeometry { self.geometry }

    fn read_sectors(&self, lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
        let offset = self.checked_range(lba, output.len())?;
        self.read_at(offset, output)
    }

    fn write_sectors(&self, lba: u64, input: &[u8]) -> Result<(), BlockError> {
        let offset = self.checked_range(lba, input.len())?;
        self.write_at(offset, input)
    }

    fn flush(&self) -> Result<(), BlockError> {
        let _lock = self.io_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut env = self.vm.attach_current_thread().map_err(|_| BlockError::FlushFailed(libc::EIO))?;
        if env.call_method(self.object.as_obj(), "flush", "()V", &[]).is_err() {
            clear_pending_exception(&mut env);
            return Err(BlockError::FlushFailed(libc::EIO));
        }
        Ok(())
    }
}


fn checked_range(geometry: BlockGeometry, lba: u64, length: usize) -> Result<u64, BlockError> {
    if length == 0 { return Err(BlockError::EmptyBuffer); }
    let length = u64::try_from(length).map_err(|_| BlockError::OutOfRange)?;
    let sector_size = u64::from(geometry.sector_size);
    if length % sector_size != 0 { return Err(BlockError::BufferNotSectorAligned); }
    let offset = lba.checked_mul(sector_size).ok_or(BlockError::OffsetOverflow)?;
    if offset > geometry.capacity_bytes || length > geometry.capacity_bytes - offset {
        return Err(BlockError::OutOfRange);
    }
    Ok(offset)
}

fn validate_geometry(capacity: jlong, sector_size: jint, writable: bool) -> Result<BlockGeometry, BlockError> {
    if capacity <= 0 { return Err(BlockError::EmptyImage); }
    if sector_size != 512 && sector_size != 4096 { return Err(BlockError::InvalidSectorSize); }
    if capacity as u64 % sector_size as u64 != 0 { return Err(BlockError::CapacityNotAligned); }
    Ok(BlockGeometry {
        capacity_bytes: capacity as u64,
        sector_size: sector_size as u32,
        sector_count: capacity as u64 / sector_size as u64,
        writable,
    })
}

fn clear_pending_exception(env: &mut JNIEnv<'_>) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kotlin_virtual_disk_geometry_accepts_raw_and_qcow_sector_contracts() {
        let geometry = validate_geometry(1024 * 1024, 512, true).unwrap();
        assert_eq!(geometry.sector_count, 2048);
        assert!(geometry.writable);
        let geometry_4k = validate_geometry(1024 * 1024, 4096, false).unwrap();
        assert_eq!(geometry_4k.sector_count, 256);
        assert!(!geometry_4k.writable);
    }

    #[test]
    fn sector_range_checks_cover_exact_end_empty_unaligned_and_overflow() {
        let geometry = validate_geometry(1024 * 1024, 512, true).unwrap();
        assert_eq!(checked_range(geometry, 2047, 512), Ok(1024 * 1024 - 512));
        assert_eq!(checked_range(geometry, 2048, 512), Err(BlockError::OutOfRange));
        assert_eq!(checked_range(geometry, u64::MAX, 512), Err(BlockError::OffsetOverflow));
        assert_eq!(checked_range(geometry, 0, 0), Err(BlockError::EmptyBuffer));
        assert_eq!(checked_range(geometry, 0, 513), Err(BlockError::BufferNotSectorAligned));
    }

    #[test]
    fn kotlin_virtual_disk_geometry_rejects_invalid_capacity_and_sector_size() {
        assert_eq!(validate_geometry(0, 512, false), Err(BlockError::EmptyImage));
        assert_eq!(validate_geometry(1024, 2048, false), Err(BlockError::InvalidSectorSize));
        assert_eq!(validate_geometry(513, 512, false), Err(BlockError::CapacityNotAligned));
    }
}
