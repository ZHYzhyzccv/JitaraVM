//! Android 匿名页 RW→RX 权限探测。仅验证 mprotect 策略，不执行探针页里的代码。

#[derive(Debug, Clone, Copy)]
pub struct JitProbeReport {
    pub page_size: usize,
    pub rw_to_rx_allowed: bool,
    pub error_code: Option<i32>,
}

pub fn probe_wx_transition() -> JitProbeReport {
    let raw_page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = if raw_page > 0 { raw_page as usize } else { 4096 };
    let mapping = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page_size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if mapping == libc::MAP_FAILED {
        return JitProbeReport { page_size, rw_to_rx_allowed: false, error_code: std::io::Error::last_os_error().raw_os_error() };
    }
    let status = unsafe { libc::mprotect(mapping, page_size, libc::PROT_READ | libc::PROT_EXEC) };
    let error_code = if status == 0 { None } else { std::io::Error::last_os_error().raw_os_error() };
    unsafe { libc::munmap(mapping, page_size); }
    JitProbeReport { page_size, rw_to_rx_allowed: status == 0, error_code }
}
