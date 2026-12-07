use crate::Os;
use alloc::vec::Vec;
use byteorder::BE;
use byteorder::ByteOrder;
use core::slice;
use uefi::guid::DEVICE_TREE_GUID;
#[cfg(target_arch = "aarch64")]
use uefi::{
    guid::SMBIOS3_TABLE_GUID,
    status::{Result, Status},
};

/// Diagnostic (old-tracker#18): hide CPUs beyond this count from the kernel by renaming their device_type, so the
/// same kernel binary can be booted with fewer CPUs. 4 = unchanged.
const MAX_CPUS: usize = 4;

/// Rename `device_type = "cpu"` to "cpx" in the /cpus/cpu@N nodes with N-th index >= `max` (the boot CPU, index 0, is
/// always kept). The FDT bytes are patched in place; the length does not change.
fn limit_cpus(fdt: &mut [u8], max: usize) {
    let be = |b: &[u8], o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize;
    if fdt.len() < 40 || max >= 4 {
        return;
    }
    let off_struct = be(fdt, 8);
    let mut pos = off_struct;
    let mut depth = 0usize;
    let mut in_cpus_depth = usize::MAX;
    let mut cpu_index = 0usize;
    let mut cur_cpu_depth = usize::MAX;
    let mut hide = false;
    while pos + 4 <= fdt.len() {
        let tok = be(fdt, pos);
        pos += 4;
        match tok {
            1 => {
                let start = pos;
                while fdt[pos] != 0 {
                    pos += 1;
                }
                let name = &fdt[start..pos];
                pos = (pos + 1 + 3) & !3;
                depth += 1;
                if depth == 2 && name == b"cpus" {
                    in_cpus_depth = 2;
                } else if depth == 3 && in_cpus_depth == 2 && name.starts_with(b"cpu@") {
                    cur_cpu_depth = 3;
                    hide = cpu_index >= max;
                    cpu_index += 1;
                    if hide {
                        // "cpu@N" -> "cpx@N": the kernel only looks at nodes named "cpu".
                        fdt[start + 2] = b'x';
                    }
                }
            }
            2 => {
                if depth == cur_cpu_depth {
                    cur_cpu_depth = usize::MAX;
                }
                if depth == in_cpus_depth {
                    in_cpus_depth = usize::MAX;
                }
                depth = depth.saturating_sub(1);
            }
            3 => {
                let len = be(fdt, pos);
                pos = (pos + 8 + len + 3) & !3;
            }
            4 => {}
            _ => break,
        }
    }
}

fn parse_dtb(os: &impl Os, address: *const u8) -> Option<(u64, u64)> {
    unsafe {
        if let Ok(fdt) = fdt::Fdt::from_ptr(address) {
            let mut rsdps_area = Vec::new();
            //println!("DTB model = {}", fdt.root().model());
            let length = fdt.total_size();
            let align = 8;
            rsdps_area.extend(core::slice::from_raw_parts(address, length));
            rsdps_area.resize(((rsdps_area.len() + (align - 1)) / align) * align, 0u8);
            limit_cpus(&mut rsdps_area, MAX_CPUS);
            let size = rsdps_area.len();
            let base = os.alloc_zeroed_page_aligned(size);
            slice::from_raw_parts_mut(base, size).copy_from_slice(&rsdps_area);
            Some((base as u64, size as u64))
        } else {
            println!("Failed to parse DTB");
            None
        }
    }
}

#[cfg(target_arch = "aarch64")]
fn find_smbios3_system(address: *const u8) -> Result<dmidecode::System<'static>> {
    unsafe {
        let smb = core::slice::from_raw_parts(address, 24);
        if let Ok(smbios) = dmidecode::EntryPoint::search(smb) {
            let smb_structure_data = core::slice::from_raw_parts(
                smbios.smbios_address() as *const u8,
                smbios.smbios_len() as usize,
            );
            for structure in smbios.structures(smb_structure_data) {
                if let Ok(sval) = structure {
                    //println!("SMBIOS: {:#?}", sval);
                    if let dmidecode::Structure::System(buf) = sval {
                        return Ok(buf);
                    }
                }
            }
        }
    }
    Err(Status::NOT_FOUND)
}

pub(crate) fn find_dtb(os: &impl Os) -> Option<(u64, u64)> {
    let cfg_tables = std::system_table().config_tables();
    for cfg_table in cfg_tables.iter() {
        if cfg_table.VendorGuid == DEVICE_TREE_GUID {
            let addr = cfg_table.VendorTable;
            return parse_dtb(os, addr as *const u8);
        }
    }

    // Firmware that publishes only ACPI but still has the board's device tree
    // in memory. Raspberry Pi 4 UEFI (pftf): its config.txt has the VideoCore
    // firmware load the board DTB, with the board fixups applied, at
    // device_tree_address (0x3e0000 since RPI_EFI.fd outgrew 2 MiB, 0x1f0000
    // before); in its default ACPI mode it is not installed as a
    // configuration table. Only addresses holding the FDT magic are used.
    #[cfg(target_arch = "aarch64")]
    for cfg_table in cfg_tables.iter() {
        if cfg_table.VendorGuid == SMBIOS3_TABLE_GUID {
            let addr = cfg_table.VendorTable;
            if let Ok(sys) = find_smbios3_system(addr as *const u8) {
                let candidates: &[usize] = match (sys.manufacturer, sys.product) {
                    ("QEMU", _) if sys.version.starts_with("virt") => &[0x4000_0000],
                    (_, product) if product.starts_with("Raspberry Pi 4") => &[0x3e_0000, 0x1f_0000],
                    _ => &[],
                };
                for &dtb_addr in candidates {
                    if unsafe { BE::read_u32(slice::from_raw_parts(dtb_addr as *const u8, 4)) }
                        == 0xd00d_feed
                    {
                        println!("DTB from firmware memory at {:#x} ({})", dtb_addr, sys.product);
                        return parse_dtb(os, dtb_addr as *const u8);
                    }
                }
            }
        }
    }

    None
}
