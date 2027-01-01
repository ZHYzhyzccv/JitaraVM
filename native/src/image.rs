//! SAF 文件描述符上的只读镜像头检查；不复制镜像，也不宣称证明 Windows 安装完整。

use std::os::fd::RawFd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageCheck {
    Qcow2 { version: u32, virtual_size: u64 },
    Raw { bytes: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError { InvalidFd, StatFailed, EmptyFile, TruncatedHeader, UnknownFormat, UnsupportedQcowVersion, InvalidQcowSize }

pub fn error_text(error: ImageError) -> &'static str {
    match error {
        ImageError::InvalidFd => "invalid file descriptor",
        ImageError::StatFailed => "fstat failed",
        ImageError::EmptyFile => "empty image file",
        ImageError::TruncatedHeader => "truncated QCOW2 header",
        ImageError::UnknownFormat => "file extension and header do not identify a supported RAW IMG or QCOW2 image",
        ImageError::UnsupportedQcowVersion => "unsupported QCOW2 version (supported: 2 or 3)",
        ImageError::InvalidQcowSize => "invalid QCOW2 virtual disk size",
    }
}

fn read_exact_at(fd: RawFd, offset: i64, target: &mut [u8]) -> Result<usize, ImageError> {
    let result = unsafe { libc::pread(fd, target.as_mut_ptr().cast(), target.len(), offset as libc::off_t) };
    if result < 0 { return Err(ImageError::StatFailed); }
    Ok(result as usize)
}

pub fn validate_fd(fd: RawFd, filename: &str) -> Result<ImageCheck, ImageError> {
    if fd < 0 { return Err(ImageError::InvalidFd); }
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 { return Err(ImageError::StatFailed); }
    let bytes = u64::try_from(stat.st_size).map_err(|_| ImageError::EmptyFile)?;
    if bytes == 0 { return Err(ImageError::EmptyFile); }

    let mut header = [0u8; 104];
    let count = read_exact_at(fd, 0, &mut header)?;
    if count >= 32 && &header[0..4] == b"QFI\xFB" {
        if count < 32 { return Err(ImageError::TruncatedHeader); }
        let version = u32::from_be_bytes(header[4..8].try_into().unwrap());
        if version != 2 && version != 3 { return Err(ImageError::UnsupportedQcowVersion); }
        if version == 3 && count < 104 { return Err(ImageError::TruncatedHeader); }
        let virtual_size = u64::from_be_bytes(header[24..32].try_into().unwrap());
        if virtual_size < 64 * 1024 * 1024 { return Err(ImageError::InvalidQcowSize); }
        return Ok(ImageCheck::Qcow2 { version, virtual_size });
    }

    let lower = filename.to_ascii_lowercase();
    if (lower.ends_with(".img") || lower.ends_with(".raw") || lower.ends_with(".bin"))
        && bytes >= 64 * 1024 * 1024
    {
        return Ok(ImageCheck::Raw { bytes });
    }
    Err(ImageError::UnknownFormat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_image_error_text_without_panicking() {
        assert!(error_text(ImageError::UnknownFormat).contains("extension"));
    }
}
