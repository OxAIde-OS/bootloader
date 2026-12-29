use redoxfs::Disk;

#[cfg(target_arch = "aarch64")]
use alloc::vec::Vec;

#[cfg(all(target_arch = "x86", target_os = "none"))]
pub use self::bios::*;

#[cfg(all(target_arch = "x86", target_os = "none"))]
#[macro_use]
mod bios;

#[cfg(any(target_arch = "riscv64", target_os = "uefi"))]
#[allow(unused_imports)]
pub use self::uefi::*;

#[cfg(any(target_arch = "riscv64", target_os = "uefi"))]
#[macro_use]
mod uefi;

#[cfg(target_arch = "aarch64")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OsMemoryAttribute {
    Device,
    NormalNonCacheable,
    NormalWriteThrough,
    NormalWriteBack,
}

#[cfg(target_arch = "aarch64")]
#[derive(Clone, Copy, Debug)]
pub struct OsMemoryAttributeRange {
    pub base: u64,
    pub size: u64,
    pub attribute: OsMemoryAttribute,
}

#[derive(Clone, Copy, Debug)]
pub enum OsHwDesc {
    Acpi(u64, u64),
    DeviceTree(u64, u64),
    NotFound,
}

#[derive(Clone, Copy, Debug)]
pub enum OsKey {
    Left,
    Right,
    Up,
    Down,
    Backspace,
    Delete,
    Enter,
    Char(char),
    Other,
}

// Keep synced with BootloaderMemoryKind in kernel
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u64)]
pub enum OsMemoryKind {
    Null = 0,
    Free = 1,
    Reclaim = 2,
    Reserved = 3,
}

// Keep synced with BootloaderMemoryEntry in kernel
#[derive(Clone, Copy, Debug)]
#[repr(C, packed(8))]
pub struct OsMemoryEntry {
    pub base: u64,
    pub size: u64,
    pub kind: OsMemoryKind,
}

#[derive(Clone, Copy, Debug)]
pub struct OsVideoMode {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub base: u64,
    /// Framebuffer pixel bytes are R,G,B,X (instead of B,G,R,X) in memory.
    pub rgbx: bool,
}

pub trait Os {
    type D: Disk;
    type V: Iterator<Item = OsVideoMode>;

    fn name(&self) -> &str;

    fn alloc_zeroed_page_aligned(&self, size: usize) -> *mut u8;

    #[allow(dead_code)]
    fn page_size(&self) -> usize;

    #[cfg(target_arch = "aarch64")]
    fn memory_attribute_ranges(&self) -> Vec<OsMemoryAttributeRange>;

    fn filesystem(
        &self,
        password_opt: Option<&[u8]>,
    ) -> syscall::Result<redoxfs::FileSystem<Self::D>>;

    fn hwdesc(&self) -> OsHwDesc;

    /// Boot-try counter (persistent firmware variable): how often the staged
    /// initfs.try/kernel.try with this identity was started. 0 when unknown.
    fn boot_try_state(&self) -> (u64, u32) {
        (0, 0)
    }

    fn set_boot_try_state(&self, _id: u64, _count: u32) {}

    /// Raw (GetVariable, SetVariable) status codes of the last try-boot state access.
    fn boot_try_status(&self) -> (usize, usize) {
        (0, 0)
    }

    /// Keep the try-boot text visible for a moment.
    fn boot_try_pause(&self) {}

    /// Memory the OS could still hand out (bytes), if the firmware can tell.
    fn free_memory(&self) -> Option<u64> {
        None
    }

    fn video_outputs(&self) -> usize;
    fn video_modes(&self, output_i: usize) -> Self::V;
    fn set_video_mode(&self, output_i: usize, mode: &mut OsVideoMode);
    fn best_resolution(&self, output_i: usize) -> Option<(u32, u32)>;

    fn get_key(&self) -> OsKey;

    /// Wait up to `ms` milliseconds for a key; `None` on timeout. The default
    /// waits indefinitely (BIOS).
    fn get_key_timeout(&self, _ms: usize) -> Option<OsKey> {
        Some(self.get_key())
    }

    fn clear_text(&self);
    fn get_text_position(&self) -> (usize, usize);
    fn set_text_position(&self, x: usize, y: usize);
    fn set_text_highlight(&self, highlight: bool);
}
