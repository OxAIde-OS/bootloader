use alloc::{string::String, vec::Vec};
use core::{cell::RefCell, mem, ptr, slice};
use std::proto::Protocol;
use uefi::{
    Handle,
    boot::LocateSearchType,
    memory::MemoryType,
    reset::ResetType,
    status::{Result, Status},
    system::SystemTable,
    text::TextInputKey,
};

use crate::os::{Os, OsHwDesc, OsKey, OsVideoMode};

use self::{
    device::{device_path_to_string, disk_device_priority},
    disk::DiskOrFileEfi,
    display::{EdidActive, Output},
    video_mode::VideoModeIter,
};

mod acpi;
mod arch;
mod device;
mod disk;
mod display;
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub mod dtb;
mod memory_map;
mod rng;
mod video_mode;

#[cfg(target_arch = "riscv64")]
pub use arch::efi_get_boot_hartid;

/// Address of the UEFI Runtime Services table, passed to the kernel so it can
/// reset through ResetSystem (the only reset that works on a Surface Pro 3).
/// SetVirtualAddressMap uses an identity map, so the address stays valid.
pub fn efi_runtime_services() -> usize {
    std::system_table().RuntimeServices as *const _ as usize
}

pub(crate) fn page_size() -> usize {
    // EDK2 always uses 4096 as the page size
    4096
}

/// Like `alloc_zeroed_page_aligned`, but the pages end below 1 GiB on aarch64
/// (the Raspberry Pi 4's SD controller can only DMA into the first GiB; the
/// firmware reads into whatever buffer it is given). Falls back to the
/// ordinary allocation if that fails.
pub(crate) fn alloc_zeroed_page_aligned_low(size: usize) -> *mut u8 {
    #[cfg(target_arch = "aarch64")]
    {
        assert!(size != 0);
        let page_size = page_size();
        let pages = size.div_ceil(page_size);
        let mut ptr = 0x3FFF_FFFF;
        let status = (std::system_table().BootServices.AllocatePages)(
            1, // AllocateMaxAddress
            MemoryType::EfiRuntimeServicesData,
            pages,
            &mut ptr,
        );
        if status.is_success() && ptr != 0 {
            let ptr = ptr as *mut u8;
            unsafe { ptr::write_bytes(ptr, 0, pages * page_size) };
            return ptr;
        }
        println!("   no memory below 1 GiB for the disk buffer ({:?})", status);
    }
    alloc_zeroed_page_aligned(size)
}

pub(crate) fn alloc_zeroed_page_aligned(size: usize) -> *mut u8 {
    assert!(size != 0);

    let page_size = page_size();
    let pages = size.div_ceil(page_size);

    let ptr = {
        // Max address mapped by src/arch paging code (8 GiB)
        let mut ptr = 0x2_0000_0000;
        status_to_result((std::system_table().BootServices.AllocatePages)(
            1,                                  // AllocateMaxAddress
            MemoryType::EfiRuntimeServicesData, // Keeps this memory out of free space list
            pages,
            &mut ptr,
        ))
        .unwrap();
        ptr as *mut u8
    };

    assert!(!ptr.is_null());
    unsafe { ptr::write_bytes(ptr, 0, pages * page_size) };
    ptr
}

pub struct OsEfi {
    st: &'static SystemTable,
    outputs: RefCell<Vec<(Output, Option<EdidActive>)>>,
}

impl OsEfi {
    pub fn new() -> Self {
        let st = std::system_table();
        let mut outputs = Vec::<(Output, Option<EdidActive>)>::new();
        {
            let guid = Output::guid();
            let mut handles = Vec::with_capacity(256);
            let mut len = handles.capacity() * mem::size_of::<Handle>();
            match status_to_result((st.BootServices.LocateHandle)(
                LocateSearchType::ByProtocol,
                &guid,
                ptr::null(),
                &mut len,
                handles.as_mut_ptr(),
            )) {
                Ok(_) => {
                    unsafe {
                        handles.set_len(len / mem::size_of::<Handle>());
                    }
                    'handles: for handle in handles {
                        //TODO: do we have to query all modes to get good edid?
                        match Output::handle_protocol(handle) {
                            Ok(output) => {
                                log::debug!(
                                    "Output {:?} at {:x}",
                                    handle,
                                    output.0.Mode.FrameBufferBase
                                );

                                if output.0.Mode.FrameBufferBase == 0 {
                                    log::debug!("Skipping output with frame buffer base of 0");
                                    continue 'handles;
                                }

                                for other_output in outputs.iter() {
                                    if output.0.Mode.FrameBufferBase
                                        == other_output.0.0.Mode.FrameBufferBase
                                    {
                                        log::debug!(
                                            "Skipping output with frame buffer base matching another output"
                                        );
                                        continue 'handles;
                                    }
                                }

                                outputs.push((
                                    output,
                                    match EdidActive::handle_protocol(handle) {
                                        Ok(efi_edid) => Some(efi_edid),
                                        Err(err) => {
                                            log::warn!(
                                                "Failed to get EFI EDID from handle {:?}: {:?}",
                                                handle,
                                                err
                                            );
                                            None
                                        }
                                    },
                                ));
                            }
                            Err(err) => {
                                log::warn!(
                                    "Failed to get Output from handle {:?}: {:?}",
                                    handle,
                                    err
                                );
                            }
                        }
                    }
                }
                Err(err) => {
                    log::warn!("Failed to locate Outputs: {:?}", err);
                }
            }
        }
        Self {
            st,
            outputs: RefCell::new(outputs),
        }
    }
}

impl Os for OsEfi {
    type D = DiskOrFileEfi;
    type V = VideoModeIter;

    #[cfg(target_arch = "aarch64")]
    fn name(&self) -> &str {
        "aarch64/UEFI"
    }

    #[cfg(target_arch = "x86_64")]
    fn name(&self) -> &str {
        "x86_64/UEFI"
    }

    #[cfg(target_arch = "riscv64")]
    fn name(&self) -> &str {
        "riscv64/UEFI"
    }

    fn alloc_zeroed_page_aligned(&self, size: usize) -> *mut u8 {
        alloc_zeroed_page_aligned(size)
    }

    fn page_size(&self) -> usize {
        page_size()
    }

    #[cfg(target_arch = "aarch64")]
    fn memory_attribute_ranges(&self) -> Vec<crate::os::OsMemoryAttributeRange> {
        memory_map::memory_attribute_ranges()
    }

    fn filesystem(
        &self,
        password_opt: Option<&[u8]>,
    ) -> syscall::Result<redoxfs::FileSystem<DiskOrFileEfi>> {
        let mut seen_enokey = false;

        // Search for RedoxFS on disks in prioritized order
        let required_mbr_part = device::loaded_mbr_partition_override();
        if let Some(part) = required_mbr_part {
            println!("A/B slot override: requiring MBR partition {}", part);
        }
        println!("Looking for RedoxFS:");
        // redox-root.cfg names the partition (by GPT GUID) that holds the root: try only that one,
        // then fall back to the live image; the other partitions are never opened.
        let cfg = device::root_cfg();
        device::set_root_partuuid(None);
        let mut attempts: Vec<(Option<[u8; 16]>, bool)> = Vec::new();
        if let Some(guid) = cfg.partuuid {
            attempts.push((Some(guid), false));
            attempts.push((None, true));
        } else {
            attempts.push((None, false));
        }
        for (want, only_live) in attempts {
            for device in disk_device_priority(want, only_live) {
                let path_str = device_path_to_string(device.device_path.0);
                if let Some(part) = required_mbr_part {
                    let needle = alloc::format!("HD(0x{part:X},MBR,");
                    if !path_str.contains(&needle) {
                        continue;
                    }
                }
                // Printed, not logged: on boards without a serial console the
                // screen is the only way to see which device a hang is on.
                if let Some(file_path) = device.file_path {
                    println!(" - {}\\{}", path_str, file_path);
                } else {
                    println!(" - {}", path_str);
                }

                let block = device.partition_offset / redoxfs::BLOCK_SIZE;
                let part_guid = device.part_guid;

                let result =
                    redoxfs::FileSystem::open(device.disk, password_opt, Some(block), false);
                println!("   at block {}: {}", block, if result.is_ok() { "RedoxFS" } else { "no" });
                match result {
                    Ok(ok) => {
                        device::set_root_partuuid(if want.is_some() { part_guid } else { None });
                        return Ok(ok);
                    }
                    Err(err) => match err.errno {
                        // Ignore header not found error
                        syscall::ENOENT => (),
                        // Bubble ENOKEY up later if we can't find another partition to return
                        syscall::ENOKEY => seen_enokey = true,
                        // Print any other errors
                        _ => {
                            log::warn!("BlockIo error: {:?}", err);
                        }
                    },
                }
            }
            if want.is_some() {
                println!("   the root partition from redox-root.cfg has no usable RedoxFS");
            }
        }

        // Let the caller prompt for a password
        if seen_enokey {
            return Err(syscall::Error::new(syscall::ENOKEY));
        }

        log::warn!("No RedoxFS partitions found");
        Err(syscall::Error::new(syscall::ENOENT))
    }

    fn rng_seed(&self, out: &mut [u8]) -> bool {
        rng::firmware_random(out).is_some()
    }

    fn root_partuuid(&self) -> Option<String> {
        device::root_partuuid().as_ref().map(crate::rootcfg::bytes_to_guid)
    }

    fn disk_write_allow(&self, hwdesc: &OsHwDesc) -> Option<String> {
        // redox-root.cfg decides; without it the NVIDIA Tegra194 boards (a shared NVMe with
        // other operating systems on it) default to "no partition may be written".
        if let Some(list) = &device::root_cfg().write_allow {
            return Some(list.join(","));
        }
        if let OsHwDesc::DeviceTree(addr, _) = *hwdesc {
            if let Ok(fdt) = unsafe { fdt::Fdt::from_ptr(addr as *const u8) } {
                let tegra194 = fdt
                    .root()
                    .compatible()
                    .all()
                    .any(|c| c.starts_with("nvidia,tegra194"));
                if tegra194 {
                    return Some(String::new());
                }
            }
        }
        None
    }

    fn hwdesc(&self) -> OsHwDesc {
        //TODO: if both DTB and ACPI are found, we should probably let the OS choose what to use?

        // For now we will prefer DTB on platforms that have it
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        if let Some((addr, size)) = dtb::find_dtb(self) {
            return OsHwDesc::DeviceTree(addr, size);
        }

        if let Some((addr, size)) = acpi::find_acpi_table_pointers(self) {
            return OsHwDesc::Acpi(addr, size);
        }

        OsHwDesc::NotFound
    }

    fn video_outputs(&self) -> usize {
        self.outputs.borrow().len()
    }

    fn video_modes(&self, output_i: usize) -> VideoModeIter {
        let output_opt = match self.outputs.borrow_mut().get_mut(output_i) {
            Some(output) => unsafe {
                // Hack to enable clone
                let ptr = output.0.0 as *mut _;
                Some(Output::new(&mut *ptr))
            },
            None => None,
        };
        VideoModeIter::new(output_opt)
    }

    fn set_video_mode(&self, output_i: usize, mode: &mut OsVideoMode) {
        //TODO: return error?
        let mut outputs = self.outputs.borrow_mut();
        let (output, _efi_edid_opt) = &mut outputs[output_i];
        status_to_result((output.0.SetMode)(output.0, mode.id)).unwrap();

        // Update with actual mode information
        mode.width = output.0.Mode.Info.HorizontalResolution;
        mode.height = output.0.Mode.Info.VerticalResolution;
        mode.base = output.0.Mode.FrameBufferBase as u64;
    }

    fn best_resolution(&self, output_i: usize) -> Option<(u32, u32)> {
        let mut outputs = self.outputs.borrow_mut();
        let (output, efi_edid_opt) = outputs.get_mut(output_i)?;

        if let Some(efi_edid) = efi_edid_opt {
            let edid =
                unsafe { slice::from_raw_parts(efi_edid.0.Edid, efi_edid.0.SizeOfEdid as usize) };

            if edid.len() > 0x3D {
                return Some((
                    (edid[0x38] as u32) | (((edid[0x3A] as u32) & 0xF0) << 4),
                    (edid[0x3B] as u32) | (((edid[0x3D] as u32) & 0xF0) << 4),
                ));
            } else {
                log::warn!("EFI EDID too small: {}", edid.len());
            }
        }

        // Fallback to the current output resolution
        Some((
            output.0.Mode.Info.HorizontalResolution,
            output.0.Mode.Info.VerticalResolution,
        ))
    }

    fn get_key(&self) -> OsKey {
        //TODO: do not unwrap

        let mut index = 0;
        status_to_result((self.st.BootServices.WaitForEvent)(
            1,
            &self.st.ConsoleIn.WaitForKey,
            &mut index,
        ))
        .unwrap();

        let mut key = TextInputKey {
            ScanCode: 0,
            UnicodeChar: 0,
        };
        maybe_retry(|| {
            status_to_result((self.st.ConsoleIn.ReadKeyStroke)(
                self.st.ConsoleIn,
                &mut key,
            ))
        })
        .unwrap();

        key_to_os_key(&key)
    }

    fn get_key_timeout(&self, ms: usize) -> Option<OsKey> {
        // Poll instead of WaitForEvent so the wait can time out.
        let mut waited = 0;
        loop {
            let mut key = TextInputKey {
                ScanCode: 0,
                UnicodeChar: 0,
            };
            match status_to_result((self.st.ConsoleIn.ReadKeyStroke)(
                self.st.ConsoleIn,
                &mut key,
            )) {
                Ok(_) => return Some(key_to_os_key(&key)),
                Err(Status::NOT_READY) => {}
                Err(_) => return Some(OsKey::Other),
            }
            if waited >= ms {
                return None;
            }
            let _ = (self.st.BootServices.Stall)(20_000);
            waited += 20;
        }
    }

    fn clear_text(&self) {
        //TODO: why does this sometimes return InvalidParameter, but otherwise appear to work?
        let _ = status_to_result((self.st.ConsoleOut.ClearScreen)(self.st.ConsoleOut));
    }

    fn get_text_position(&self) -> (usize, usize) {
        (
            self.st.ConsoleOut.Mode.CursorColumn as usize,
            self.st.ConsoleOut.Mode.CursorRow as usize,
        )
    }

    fn set_text_position(&self, x: usize, y: usize) {
        // Ignore error because Tow-Boot appears to not implement this
        let _ = status_to_result((self.st.ConsoleOut.SetCursorPosition)(
            self.st.ConsoleOut,
            x,
            y,
        ));
    }

    fn set_text_highlight(&self, highlight: bool) {
        let attr = if highlight { 0x70 } else { 0x07 };
        status_to_result((self.st.ConsoleOut.SetAttribute)(self.st.ConsoleOut, attr)).unwrap();
    }
}

fn key_to_os_key(key: &TextInputKey) -> OsKey {
    match key.ScanCode {
        0 => match key.UnicodeChar {
            8 => OsKey::Backspace,
            13 => OsKey::Enter,
            w => match char::from_u32(w as u32) {
                Some(c) => OsKey::Char(c),
                None => OsKey::Other,
            },
        },
        1 => OsKey::Up,
        2 => OsKey::Down,
        3 => OsKey::Right,
        4 => OsKey::Left,
        8 => OsKey::Delete,
        _ => OsKey::Other,
    }
}

fn status_to_result(status: Status) -> Result<usize> {
    match status {
        Status(ok) if status.is_success() => Ok(ok),
        err => Err(err),
    }
}

fn maybe_retry<T, F>(mut func: F) -> Result<T>
where
    F: FnMut() -> Result<T>,
{
    let mut retry = 0;
    while retry < 16 {
        match func() {
            Ok(ok) => return Ok(ok),
            Err(Status::NOT_READY) => retry += 1,
            err => return err,
        }
    }
    Err(Status::NOT_READY)
}

fn set_max_mode(output: &uefi::text::TextOutput) -> Result<()> {
    let mut max_i = None;
    let mut max_w = 0;
    let mut max_h = 0;

    for i in 0..output.Mode.MaxMode as usize {
        let mut w = 0;
        let mut h = 0;
        if (output.QueryMode)(output, i, &mut w, &mut h).is_success() {
            if w >= max_w && h >= max_h {
                max_i = Some(i);
                max_w = w;
                max_h = h;
            }
        }
    }

    if let Some(i) = max_i {
        status_to_result((output.SetMode)(output, i))?;
    }

    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> Status {
    let uefi = std::system_table();

    let _ = (uefi.BootServices.SetWatchdogTimer)(0, 0, 0, ptr::null());

    if let Err(err) = set_max_mode(uefi.ConsoleOut) {
        println!("Failed to set max mode: {:?}", err);
    }

    if let Err(err) = arch::main() {
        panic!("App error: {:?}", err);
    }

    (uefi.RuntimeServices.ResetSystem)(ResetType::Cold, Status(0), 0, ptr::null());
}
