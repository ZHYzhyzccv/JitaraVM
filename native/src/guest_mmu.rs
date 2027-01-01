//! 阶段 1 的软件页映射验证模块。
//!
//! 该模块仅用于验证 Guest 地址映射与权限检查的基本行为，支持常见
//! ARM64 页粒度（4 KiB / 16 KiB / 64 KiB）。它不是完整的 ARMv8
//! Stage-1 页表遍历器，也不实现 TTBR/TCR/MAIR、ASID、TLB shootdown、
//! Stage-2 翻译或 Windows 内核要求的异常语义。

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagePerms {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessType {
    Read,
    Write,
    Execute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageGranule {
    G4K,
    G16K,
    G64K,
}

impl PageGranule {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::G4K => 4 * 1024,
            Self::G16K => 16 * 1024,
            Self::G64K => 64 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmuError {
    Unmapped,
    PermissionDenied,
    Unaligned,
    UnsupportedGranule,
}

#[derive(Debug)]
pub struct SoftwarePageMap {
    pages: BTreeMap<u64, (u64, PagePerms)>,
    granule: PageGranule,
    page_mask: u64,
}

impl Default for SoftwarePageMap {
    fn default() -> Self {
        Self::with_granule(PageGranule::G4K)
    }
}

impl SoftwarePageMap {
    pub fn with_granule(granule: PageGranule) -> Self {
        let page_mask = granule.bytes() - 1;
        Self {
            pages: BTreeMap::new(),
            granule,
            page_mask,
        }
    }

    /// Constructs a map for one of the ARM64 translation granules supported here.
    pub fn with_page_size(page_size: u64) -> Result<Self, MmuError> {
        let granule = match page_size {
            4_096 => PageGranule::G4K,
            16_384 => PageGranule::G16K,
            65_536 => PageGranule::G64K,
            _ => return Err(MmuError::UnsupportedGranule),
        };
        Ok(Self::with_granule(granule))
    }

    pub const fn page_size(&self) -> u64 {
        self.granule.bytes()
    }

    /// Maps one aligned Guest virtual page to one aligned Guest physical page.
    pub fn map_page(
        &mut self,
        virtual_page: u64,
        physical_page: u64,
        perms: PagePerms,
    ) -> Result<(), MmuError> {
        if virtual_page & self.page_mask != 0 || physical_page & self.page_mask != 0 {
            return Err(MmuError::Unaligned);
        }
        self.pages.insert(virtual_page, (physical_page, perms));
        Ok(())
    }

    /// Translates a Guest virtual address and preserves the page offset.
    pub fn translate(&self, virtual_address: u64, access: AccessType) -> Result<u64, MmuError> {
        let virtual_page = virtual_address & !self.page_mask;
        let offset = virtual_address & self.page_mask;
        let (physical_page, perms) = self.pages.get(&virtual_page).ok_or(MmuError::Unmapped)?;
        let allowed = match access {
            AccessType::Read => perms.read,
            AccessType::Write => perms.write,
            AccessType::Execute => perms.execute,
        };
        if !allowed {
            return Err(MmuError::PermissionDenied);
        }
        Ok(*physical_page | offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RX: PagePerms = PagePerms { read: true, write: false, execute: true };
    const RW: PagePerms = PagePerms { read: true, write: true, execute: false };

    #[test]
    fn default_map_keeps_stage1d_four_kib_behavior() {
        let mut map = SoftwarePageMap::default();
        assert_eq!(map.page_size(), 4_096);
        map.map_page(0x4000, 0x8000, RX).unwrap();
        assert_eq!(map.translate(0x4123, AccessType::Read), Ok(0x8123));
        assert_eq!(map.translate(0x4123, AccessType::Execute), Ok(0x8123));
        assert_eq!(map.translate(0x4123, AccessType::Write), Err(MmuError::PermissionDenied));
        assert_eq!(map.translate(0x9000, AccessType::Read), Err(MmuError::Unmapped));
    }

    #[test]
    fn supports_sixteen_kib_guest_pages() {
        let mut map = SoftwarePageMap::with_page_size(16_384).unwrap();
        map.map_page(0x1_0000, 0x8_0000, RW).unwrap();
        assert_eq!(map.translate(0x1_3ABC, AccessType::Write), Ok(0x8_3ABC));
        assert_eq!(map.translate(0x1_3ABC, AccessType::Execute), Err(MmuError::PermissionDenied));
        assert_eq!(map.map_page(0x1_1000, 0x9_0000, RX), Err(MmuError::Unaligned));
    }

    #[test]
    fn supports_sixty_four_kib_guest_pages() {
        let mut map = SoftwarePageMap::with_granule(PageGranule::G64K);
        map.map_page(0x2_0000, 0xA_0000, RX).unwrap();
        assert_eq!(map.translate(0x2_FFFF, AccessType::Execute), Ok(0xA_FFFF));
        assert_eq!(map.translate(0x3_0000, AccessType::Read), Err(MmuError::Unmapped));
    }

    #[test]
    fn rejects_unknown_page_granules() {
        assert_eq!(SoftwarePageMap::with_page_size(8_192).err(), Some(MmuError::UnsupportedGranule));
    }
}
