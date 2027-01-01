//! Read/write RAW virtual-disk block backend.
//!
//! This is a real positioned-I/O backend for regular files. It deliberately
//! does not claim QCOW2/VHD/VMDK support; those formats need independent
//! container parsers before they can expose a virtual block address space.

use std::fmt;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockError {
    InvalidFd,
    InvalidHandle,
    DeviceBusy,
    HandleExhausted,
    DescriptorDupFailed(i32),
    MetadataFailed(i32),
    NotRegularFile,
    InvalidSectorSize,
    EmptyImage,
    CapacityNotAligned,
    ReadOnly,
    WriteOnlyDescriptor,
    EmptyBuffer,
    BufferNotSectorAligned,
    OutOfRange,
    OffsetOverflow,
    ReadFailed(i32),
    WriteFailed(i32),
    UnexpectedEof,
    FlushFailed(i32),
}

impl fmt::Display for BlockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFd => write!(f, "无效的文件描述符"),
            Self::InvalidHandle => write!(f, "块设备句柄无效或已经关闭"),
            Self::DeviceBusy => write!(f, "块设备仍被虚拟设备占用，暂时不能关闭"),
            Self::HandleExhausted => write!(f, "块设备句柄空间已耗尽"),
            Self::DescriptorDupFailed(code) => write!(f, "复制文件描述符失败（errno={code}）"),
            Self::MetadataFailed(code) => write!(f, "读取磁盘文件元数据失败（errno={code}）"),
            Self::NotRegularFile => write!(f, "RAW 后端只接受可定位的普通文件"),
            Self::InvalidSectorSize => write!(f, "扇区大小仅支持 512 或 4096 bytes"),
            Self::EmptyImage => write!(f, "磁盘镜像为空"),
            Self::CapacityNotAligned => write!(f, "镜像容量不是逻辑扇区大小的整数倍"),
            Self::ReadOnly => write!(f, "磁盘以只读方式打开，不能执行写入"),
            Self::WriteOnlyDescriptor => write!(f, "文件描述符为只写模式，不能用于虚拟磁盘读取"),
            Self::EmptyBuffer => write!(f, "I/O 缓冲区不能为空"),
            Self::BufferNotSectorAligned => write!(f, "I/O 缓冲区长度必须按扇区对齐"),
            Self::OutOfRange => write!(f, "扇区访问超出虚拟磁盘容量"),
            Self::OffsetOverflow => write!(f, "磁盘偏移超出宿主 off_t 范围"),
            Self::ReadFailed(code) => write!(f, "RAW 磁盘读取失败（errno={code}）"),
            Self::WriteFailed(code) => write!(f, "RAW 磁盘写入失败（errno={code}）"),
            Self::UnexpectedEof => write!(f, "磁盘读取提前到达文件末尾"),
            Self::FlushFailed(code) => write!(f, "磁盘同步失败（errno={code}）"),
        }
    }
}

/// Common guest-visible block contract. Format adapters may implement this
/// interface (RAW now; QCOW2/VHD/VMDK adapters can be added independently).
/// The trait is intentionally sector-based so a future virtual NVMe controller
/// does not depend on any particular container format.
pub trait BlockDevice: Send + Sync {
    fn geometry(&self) -> BlockGeometry;
    fn read_sectors(&self, lba: u64, output: &mut [u8]) -> Result<(), BlockError>;
    fn write_sectors(&self, lba: u64, input: &[u8]) -> Result<(), BlockError>;
    fn flush(&self) -> Result<(), BlockError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockGeometry {
    pub capacity_bytes: u64,
    pub sector_size: u32,
    pub sector_count: u64,
    pub writable: bool,
}

/// A positioned-I/O RAW image backend. The constructor duplicates the input
/// FD, so the caller may close its ParcelFileDescriptor after construction.
pub struct RawBlockDevice {
    file: File,
    geometry: BlockGeometry,
}

impl RawBlockDevice {
    /// Duplicate and inspect a borrowed regular-file descriptor.
    ///
    /// SAFETY: `fd` must be a live descriptor for the duration of this call.
    /// The duplicate is owned by this object afterwards.
    pub fn from_fd(fd: RawFd, sector_size: u32) -> Result<Self, BlockError> {
        if fd < 0 {
            return Err(BlockError::InvalidFd);
        }
        if sector_size != 512 && sector_size != 4096 {
            return Err(BlockError::InvalidSectorSize);
        }

        let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if duplicate < 0 {
            return Err(BlockError::DescriptorDupFailed(last_errno()));
        }
        let file = unsafe { File::from_raw_fd(duplicate) };
        let metadata = file.metadata().map_err(|error| {
            BlockError::MetadataFailed(error.raw_os_error().unwrap_or(libc::EIO))
        })?;
        if !metadata.is_file() {
            return Err(BlockError::NotRegularFile);
        }

        let capacity_bytes = metadata.len();
        if capacity_bytes == 0 {
            return Err(BlockError::EmptyImage);
        }
        if capacity_bytes % u64::from(sector_size) != 0 {
            return Err(BlockError::CapacityNotAligned);
        }

        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(BlockError::MetadataFailed(last_errno()));
        }
        let access_mode = flags & libc::O_ACCMODE;
        if access_mode == libc::O_WRONLY {
            return Err(BlockError::WriteOnlyDescriptor);
        }
        let writable = access_mode == libc::O_RDWR;
        let sector_count = capacity_bytes / u64::from(sector_size);

        Ok(Self {
            file,
            geometry: BlockGeometry {
                capacity_bytes,
                sector_size,
                sector_count,
                writable,
            },
        })
    }

    pub fn geometry(&self) -> BlockGeometry {
        self.geometry
    }

    /// Read whole logical sectors using pread; the shared file offset is untouched.
    pub fn read_sectors(&self, lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
        let offset = self.checked_range(lba, output.len())?;
        positioned_read_exact(self.file.as_raw_fd(), offset, output)
    }

    /// Write whole logical sectors using pwrite. Flush remains an explicit operation.
    pub fn write_sectors(&self, lba: u64, input: &[u8]) -> Result<(), BlockError> {
        if !self.geometry.writable {
            return Err(BlockError::ReadOnly);
        }
        let offset = self.checked_range(lba, input.len())?;
        positioned_write_all(self.file.as_raw_fd(), offset, input)
    }

    /// Persist pending data and metadata before reporting a successful flush.
    pub fn flush(&self) -> Result<(), BlockError> {
        if !self.geometry.writable {
            return Ok(());
        }
        let result = unsafe { libc::fdatasync(self.file.as_raw_fd()) };
        if result == 0 {
            Ok(())
        } else {
            Err(BlockError::FlushFailed(last_errno()))
        }
    }

    fn checked_range(&self, lba: u64, buffer_len: usize) -> Result<libc::off_t, BlockError> {
        if buffer_len == 0 {
            return Err(BlockError::EmptyBuffer);
        }
        let sector_size = self.geometry.sector_size as usize;
        if buffer_len % sector_size != 0 {
            return Err(BlockError::BufferNotSectorAligned);
        }
        let sector_count = (buffer_len / sector_size) as u64;
        let end_lba = lba.checked_add(sector_count).ok_or(BlockError::OutOfRange)?;
        if end_lba > self.geometry.sector_count {
            return Err(BlockError::OutOfRange);
        }
        let byte_offset = lba
            .checked_mul(u64::from(self.geometry.sector_size))
            .ok_or(BlockError::OffsetOverflow)?;
        libc::off_t::try_from(byte_offset).map_err(|_| BlockError::OffsetOverflow)
    }
}

impl BlockDevice for RawBlockDevice {
    fn geometry(&self) -> BlockGeometry {
        RawBlockDevice::geometry(self)
    }

    fn read_sectors(&self, lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
        RawBlockDevice::read_sectors(self, lba, output)
    }

    fn write_sectors(&self, lba: u64, input: &[u8]) -> Result<(), BlockError> {
        RawBlockDevice::write_sectors(self, lba, input)
    }

    fn flush(&self) -> Result<(), BlockError> {
        RawBlockDevice::flush(self)
    }
}

/// Shared backend probe used by JNI diagnostics and future machine-device tests.
pub fn probe_first_sector(device: &dyn BlockDevice) -> Result<(BlockGeometry, usize), BlockError> {
    let geometry = device.geometry();
    let mut first_sector = vec![0u8; geometry.sector_size as usize];
    device.read_sectors(0, &mut first_sector)?;
    let non_zero_bytes = first_sector.iter().filter(|byte| **byte != 0).count();
    Ok((geometry, non_zero_bytes))
}

fn positioned_read_exact(fd: RawFd, mut offset: libc::off_t, mut output: &mut [u8]) -> Result<(), BlockError> {
    while !output.is_empty() {
        let result = unsafe { libc::pread(fd, output.as_mut_ptr().cast(), output.len(), offset) };
        if result < 0 {
            let code = last_errno();
            if code == libc::EINTR {
                continue;
            }
            return Err(BlockError::ReadFailed(code));
        }
        if result == 0 {
            return Err(BlockError::UnexpectedEof);
        }
        let count = result as usize;
        offset = offset.checked_add(result as libc::off_t).ok_or(BlockError::OffsetOverflow)?;
        output = &mut output[count..];
    }
    Ok(())
}

fn positioned_write_all(fd: RawFd, mut offset: libc::off_t, mut input: &[u8]) -> Result<(), BlockError> {
    while !input.is_empty() {
        let result = unsafe { libc::pwrite(fd, input.as_ptr().cast(), input.len(), offset) };
        if result < 0 {
            let code = last_errno();
            if code == libc::EINTR {
                continue;
            }
            return Err(BlockError::WriteFailed(code));
        }
        if result == 0 {
            return Err(BlockError::WriteFailed(libc::EIO));
        }
        let count = result as usize;
        offset = offset.checked_add(result as libc::off_t).ok_or(BlockError::OffsetOverflow)?;
        input = &input[count..];
    }
    Ok(())
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_image(size: u64) -> (std::path::PathBuf, File) {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("jitaravm-raw-{stamp}-{}.img", std::process::id()));
        let file = OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
        file.set_len(size).unwrap();
        (path, file)
    }

    #[test]
    fn reads_and_writes_aligned_sectors_without_changing_file_cursor() {
        let (path, mut source) = temporary_image(8192);
        source.seek(SeekFrom::Start(77)).unwrap();
        source.write_all(&[0x5A; 512]).unwrap();
        source.seek(SeekFrom::Start(77)).unwrap();
        let device = RawBlockDevice::from_fd(source.as_raw_fd(), 512).unwrap();
        assert_eq!(device.geometry().sector_count, 16);
        assert!(device.geometry().writable);

        let mut readback = vec![0u8; 512];
        device.read_sectors(0, &mut readback).unwrap();
        assert_eq!(&readback[77..], &[0x5A; 435]);
        assert_eq!(source.stream_position().unwrap(), 77);

        let payload = vec![0xA5; 1024];
        device.write_sectors(2, &payload).unwrap();
        device.flush().unwrap();
        let mut verify = vec![0; 1024];
        device.read_sectors(2, &mut verify).unwrap();
        assert_eq!(verify, payload);
        drop(device);
        drop(source);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_unaligned_and_out_of_range_access() {
        let (path, source) = temporary_image(4096);
        let device = RawBlockDevice::from_fd(source.as_raw_fd(), 512).unwrap();
        assert_eq!(device.read_sectors(0, &mut [0u8; 511]), Err(BlockError::BufferNotSectorAligned));
        assert_eq!(device.read_sectors(8, &mut [0u8; 512]), Err(BlockError::OutOfRange));
        drop(device);
        drop(source);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn read_only_descriptor_rejects_writes() {
        let (path, writable_file) = temporary_image(4096);
        drop(writable_file);
        let read_only = File::open(&path).unwrap();
        let device = RawBlockDevice::from_fd(read_only.as_raw_fd(), 512).unwrap();
        assert!(!device.geometry().writable);
        assert_eq!(device.write_sectors(0, &[1u8; 512]), Err(BlockError::ReadOnly));
        drop(device);
        drop(read_only);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_non_aligned_capacity_and_bad_sector_size() {
        let (path, source) = temporary_image(4097);
        assert_eq!(RawBlockDevice::from_fd(source.as_raw_fd(), 512).err(), Some(BlockError::CapacityNotAligned));
        assert_eq!(RawBlockDevice::from_fd(source.as_raw_fd(), 1024).err(), Some(BlockError::InvalidSectorSize));
        drop(source);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn raw_backend_probe_uses_the_common_block_device_trait() {
        let (path, source) = temporary_image(4096);
        let device = RawBlockDevice::from_fd(source.as_raw_fd(), 512).unwrap();
        let (geometry, non_zero) = probe_first_sector(&device).unwrap();
        assert_eq!(geometry.sector_count, 8);
        assert_eq!(non_zero, 0);
        drop(device);
        drop(source);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_last_sector_at_exact_capacity_boundary() {
        let (path, source) = temporary_image(4096);
        let device = RawBlockDevice::from_fd(source.as_raw_fd(), 4096).unwrap();
        let mut sector = [0u8; 4096];
        device.read_sectors(0, &mut sector).unwrap();
        assert_eq!(device.geometry().sector_count, 1);
        drop(device);
        drop(source);
        std::fs::remove_file(path).unwrap();
    }
}
