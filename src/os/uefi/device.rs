use alloc::{string::String, vec, vec::Vec};
use core::{fmt::Write, mem, ptr, slice};
use uefi::{
    Handle,
    device::{
        DevicePath, DevicePathAcpiType, DevicePathBbsType, DevicePathEndType,
        DevicePathHardwareType, DevicePathMediaType, DevicePathMessagingType, DevicePathType,
    },
    guid::Guid,
    status::Status,
};
use redoxfs::Disk as _;
use uefi_std::{fs::FileSystem, loaded_image::LoadedImage, proto::Protocol};

use super::disk::{DiskEfi, DiskOrFileEfi};

#[derive(Debug)]
enum DevicePathRelation {
    This,
    Parent(usize),
    Child(usize),
    None,
}

fn device_path_relation(a_path: &DevicePath, b_path: &DevicePath) -> DevicePathRelation {
    let mut a_iter = DevicePathIter::new(a_path);
    let mut b_iter = DevicePathIter::new(b_path);
    loop {
        match (a_iter.next(), b_iter.next()) {
            (None, None) => return DevicePathRelation::This,
            (None, Some(_)) => return DevicePathRelation::Parent(b_iter.count()),
            (Some(_), None) => return DevicePathRelation::Child(a_iter.count()),
            (Some((a_node, a_data)), Some((b_node, b_data))) => {
                if a_node.Type != b_node.Type {
                    return DevicePathRelation::None;
                }

                if a_node.SubType != b_node.SubType {
                    return DevicePathRelation::None;
                }

                if a_data != b_data {
                    return DevicePathRelation::None;
                }
            }
        }
    }
}

fn esp_live_image(esp_handle: Handle, esp_device_path: &DevicePath) -> Option<Vec<u8>> {
    let mut esp_fs = match FileSystem::handle_protocol(esp_handle) {
        Ok(esp_fs) => esp_fs,
        Err(err) => {
            log::warn!("Failed to find SimpleFileSystem protocol: {:?}", err);
            return None;
        }
    };

    let mut root = match esp_fs.root() {
        Ok(root) => root,
        Err(err) => {
            log::warn!("Failed to open ESP filesystem: {:?}", err);
            return None;
        }
    };

    const fn as_utf16_str<const N: usize>(s: [u8; N]) -> [u16; N] {
        let mut ret = [0; N];
        let mut i = 0;
        while i < N {
            ret[i] = s[i] as u16;
            i += 1;
        }
        ret
    }

    let filename = const { &as_utf16_str(*b"redox-live.iso\0") };
    let mut live_image = match root.open(filename) {
        Ok(live_image) => live_image,
        Err(Status::NOT_FOUND) => return None,
        Err(err) => {
            log::warn!(
                "Failed to open {}\\redox-live.iso: {:?}",
                device_path_to_string(esp_device_path),
                err
            );
            return None;
        }
    };

    let mut buffer = Vec::new();

    live_image.read_to_end(&mut buffer).unwrap();

    Some(buffer)
}

pub struct DiskDevice {
    pub handle: Handle,
    pub disk: DiskOrFileEfi,
    pub partition_offset: u64,
    pub device_path: DevicePathProtocol,
    pub file_path: Option<&'static str>,
    /// GPT partition name (UTF-16 entry name), for partition handles
    pub gpt_name: Option<String>,
}

/// GPT partition that holds the stable recovery/live image.
const RECOVERY_NAME: &str = "REDOX-RECOVERY";

/// 1-based GPT entry number from the HD() node at the end of a partition's device path.
fn partition_number(device_path: &DevicePath) -> Option<u32> {
    let mut number = None;
    for (node, data) in DevicePathIter::new(device_path) {
        if node.Type == DevicePathType::Media as u8
            && matches!(DevicePathMediaType::try_from(node.SubType), Ok(DevicePathMediaType::Harddrive))
            && data.len() == mem::size_of::<DevicePathHarddrive>()
        {
            number = Some(u32::from_le_bytes([data[0], data[1], data[2], data[3]]));
        }
    }
    number
}

/// Read the name of GPT entry `number` (1-based) from the whole-disk block device.
fn gpt_partition_name(disk: &mut super::disk::DiskEfi, number: u32) -> Option<String> {
    const CHUNK: usize = 4096;
    let sector = disk.0.Media.BlockSize as u64;
    if number == 0 || sector == 0 {
        return None;
    }
    let mut read = |offset: u64| -> Option<Vec<u8>> {
        let mut buf = vec![0u8; CHUNK];
        unsafe { disk.read_at(offset / CHUNK as u64, &mut buf).ok()? };
        Some(buf)
    };
    let first = read(0)?;
    let header = first.get(sector as usize..sector as usize + 92)?;
    if &header[0..8] != b"EFI PART" {
        return None;
    }
    let entries_lba = u64::from_le_bytes(header[72..80].try_into().ok()?);
    let count = u32::from_le_bytes(header[80..84].try_into().ok()?);
    let size = u32::from_le_bytes(header[84..88].try_into().ok()?) as u64;
    if number > count || size < 128 || CHUNK as u64 % size != 0 {
        return None;
    }
    let offset = entries_lba * sector + (number as u64 - 1) * size;
    let chunk = read(offset - offset % CHUNK as u64)?;
    let entry = chunk.get((offset % CHUNK as u64) as usize..)?.get(..128)?;
    let name: Vec<u16> = entry[56..128]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&c| c != 0)
        .collect();
    Some(String::from_utf16_lossy(&name))
}

/// Optional A/B slot selector: if this bootloader binary was loaded from a
/// path containing `test.efi` (case-insensitive, e.g. `EFI/redox/test.efi`),
/// restrict RedoxFS discovery to MBR partition 3 (the TEST slot).
pub fn loaded_mbr_partition_override() -> Option<u32> {
    let loaded_image = LoadedImage::handle_protocol(std::handle()).ok()?;
    if loaded_image.0.FilePath == 0 {
        return None;
    }
    let fp = unsafe { &*(loaded_image.0.FilePath as *const DevicePath) };
    let path = device_path_to_string(fp).to_ascii_lowercase();
    if path.contains("test.efi") {
        Some(3)
    } else {
        None
    }
}

pub fn disk_device_priority() -> Vec<DiskDevice> {
    // Get the handle of the partition this program was loaded from, which should be the ESP
    let esp_handle = match LoadedImage::handle_protocol(std::handle()) {
        Ok(loaded_image) => {
            // Lets an exception address on screen be mapped to the binary.
            println!(
                "   bootloader image at {:#x}, {:#x} bytes",
                loaded_image.0.ImageBase, loaded_image.0.ImageSize
            );
            loaded_image.0.DeviceHandle
        }
        Err(err) => {
            log::warn!("Failed to find LoadedImage protocol: {:?}", err);
            return Vec::new();
        }
    };

    // Get the device path of the ESP
    let esp_device_path = match DevicePathProtocol::handle_protocol(esp_handle) {
        Ok(ok) => ok,
        Err(err) => {
            log::warn!(
                "Failed to find device path protocol on {:?}: {:?}",
                esp_handle,
                err
            );
            return Vec::new();
        }
    };

    if cfg!(feature = "live") {
        // First try to get a live image from redox-live.iso. This is required to support netbooting.
        if let Some(buffer) = esp_live_image(esp_handle, esp_device_path.0) {
            return vec![DiskDevice {
                handle: esp_handle,
                // Support both a copy of livedisk.iso and a standalone redoxfs partition
                partition_offset: if &buffer[512..520] == b"EFI PART" {
                    //TODO: get block from partition table
                    2 * crate::MIBI as u64
                } else {
                    0
                },
                disk: DiskOrFileEfi::File(buffer),
                device_path: esp_device_path,
                file_path: Some("redox-live.iso"),
                gpt_name: None,
            }];
        }
    }

    // Get all block I/O handles along with their block I/O implementations and device paths
    println!("   listing block devices");
    let handles = match DiskEfi::locate_handle() {
        Ok(ok) => ok,
        Err(err) => {
            log::warn!("Failed to find block I/O handles: {:?}", err);
            Vec::new()
        }
    };
    let mut devices = Vec::with_capacity(handles.len());
    for handle in handles {
        let disk = match DiskEfi::handle_protocol(handle) {
            Ok(ok) => ok,
            Err(err) => {
                log::warn!(
                    "Failed to find block I/O protocol on {:?}: {:?}",
                    handle,
                    err
                );
                continue;
            }
        };

        println!(
            "   block device {:?}: present {} partition {} block size {} last block {} io align {}",
            handle,
            disk.0.Media.MediaPresent,
            disk.0.Media.LogicalPartition,
            disk.0.Media.BlockSize,
            disk.0.Media.LastBlock,
            disk.0.Media.IoAlign
        );
        if !disk.0.Media.MediaPresent {
            continue;
        }

        let device_path = match DevicePathProtocol::handle_protocol(handle) {
            Ok(ok) => ok,
            Err(err) => {
                log::warn!(
                    "Failed to find device path protocol on {:?}: {:?}",
                    handle,
                    err
                );
                continue;
            }
        };

        devices.push(DiskDevice {
            handle,
            partition_offset: if disk.0.Media.LogicalPartition {
                0
            } else {
                //TODO: get block from partition table
                2 * crate::MIBI as u64
            },
            disk: DiskOrFileEfi::Disk(disk),
            device_path,
            file_path: None,
            gpt_name: None,
        });
    }

    // Partitions: read through the whole-disk parent (see disk.rs).
    for i in 0..devices.len() {
        let Some(start_lba) = harddrive_partition_start(devices[i].device_path.0) else {
            continue;
        };
        if !matches!(&devices[i].disk, DiskOrFileEfi::Disk(d) if d.0.Media.LogicalPartition) {
            continue;
        }
        let parent = (0..devices.len()).find(|&j| {
            j != i
                && matches!(
                    device_path_relation(devices[j].device_path.0, devices[i].device_path.0),
                    DevicePathRelation::Parent(0)
                )
                && matches!(&devices[j].disk, DiskOrFileEfi::Disk(d) if !d.0.Media.LogicalPartition)
        });
        let Some(j) = parent else {
            println!("   {:?}: no parent disk, reading through the partition", devices[i].handle);
            continue;
        };
        let (io, bs) = match &mut devices[j].disk {
            DiskOrFileEfi::Disk(d) => (&mut *d.0 as *mut _, d.0.Media.BlockSize as u64),
            _ => continue,
        };
        let start_bytes = start_lba * bs;
        println!(
            "   {:?}: using parent disk at LBA {} ({:?})",
            devices[i].handle, start_lba, devices[j].handle
        );
        if let DiskOrFileEfi::Disk(d) = &mut devices[i].disk {
            d.2 = Some(super::disk::ParentDisk { io, start_bytes });
        }
    }

    // Name the GPT partitions: read the parent disk's partition table
    for part_i in 0..devices.len() {
        let is_partition = match &devices[part_i].disk {
            DiskOrFileEfi::Disk(disk) => disk.0.Media.LogicalPartition,
            _ => false,
        };
        if !is_partition {
            continue;
        }
        let Some(number) = partition_number(devices[part_i].device_path.0) else {
            continue;
        };
        let mut name = None;
        for disk_i in 0..devices.len() {
            if disk_i == part_i {
                continue;
            }
            let whole = matches!(&devices[disk_i].disk, DiskOrFileEfi::Disk(d) if !d.0.Media.LogicalPartition);
            if !whole {
                continue;
            }
            if let DevicePathRelation::Child(0) = device_path_relation(
                devices[part_i].device_path.0,
                devices[disk_i].device_path.0,
            ) {
                if let DiskOrFileEfi::Disk(disk) = &mut devices[disk_i].disk {
                    name = gpt_partition_name(disk, number);
                }
                break;
            }
        }
        if let Some(name) = &name {
            log::debug!(" - partition {} is named {:?}", number, name);
        }
        devices[part_i].gpt_name = name;
    }

    // Find possible boot disks
    let mut boot_disks = Vec::with_capacity(1);
    {
        let mut i = 0;
        while i < devices.len() {
            if let DevicePathRelation::Parent(0) =
                device_path_relation(devices[i].device_path.0, esp_device_path.0)
            {
                boot_disks.push(devices.remove(i));
                continue;
            }

            i += 1;
        }
    }

    // Find all children of possible boot devices
    let mut priority = Vec::with_capacity(devices.capacity());
    for boot_disk in boot_disks {
        let mut i = 0;
        while i < devices.len() {
            // Only prioritize non-ESP devices
            if devices[i].handle != esp_handle {
                if let DevicePathRelation::Child(0) =
                    device_path_relation(devices[i].device_path.0, boot_disk.device_path.0)
                {
                    priority.push(devices.remove(i));
                    continue;
                }
            }

            i += 1;
        }

        priority.push(boot_disk);
    }

    // Add any remaining devices
    priority.extend(devices);

    // The REDOX-RECOVERY partition holds a small, stable image meant to be
    // loaded into RAM. The live loader prefers it (the main root can be far
    // larger than memory); everything else only falls back to it when no
    // other RedoxFS can be opened.
    let (recovery, mut others): (Vec<_>, Vec<_>) = priority
        .into_iter()
        .partition(|d| d.gpt_name.as_deref() == Some(RECOVERY_NAME));
    if cfg!(feature = "live") {
        let mut ordered = recovery;
        ordered.append(&mut others);
        ordered
    } else {
        others.extend(recovery);
        others
    }
}

#[repr(C, packed)]
#[allow(dead_code)]
struct DevicePathHarddrive {
    partition_number: u32,
    partition_start: u64,
    partition_size: u64,
    partition_signature: [u8; 16],
    partition_format: u8,
    signature_type: u8,
}

/// First block of the partition if the last node of `path` is a HardDrive
/// media node.
fn harddrive_partition_start(path: &DevicePath) -> Option<u64> {
    let (node, data) = DevicePathIter::new(path).last()?;
    if node.Type != DevicePathType::Media as u8 || node.SubType != DevicePathMediaType::Harddrive as u8 {
        return None;
    }
    if data.len() != mem::size_of::<DevicePathHarddrive>() {
        return None;
    }
    let hd = unsafe { ptr::read_unaligned(data.as_ptr() as *const DevicePathHarddrive) };
    Some(unsafe { ptr::read_unaligned(ptr::addr_of!(hd.partition_start)) })
}

pub fn device_path_to_string(device_path: &DevicePath) -> String {
    let mut s = String::new();
    for (node, node_data) in DevicePathIter::new(device_path) {
        let read_u16 = |i: usize| -> u16 { (node_data[i] as u16) | (node_data[i + 1] as u16) << 8 };

        let read_u32 = |i: usize| -> u32 {
            (node_data[i] as u32)
                | (node_data[i + 1] as u32) << 8
                | (node_data[i + 2] as u32) << 16
                | (node_data[i + 3] as u32) << 24
        };

        if !s.is_empty() {
            s.push('/');
        }

        let _ = match DevicePathType::try_from(node.Type) {
            Ok(path_type) => match path_type {
                DevicePathType::Hardware => match DevicePathHardwareType::try_from(node.SubType) {
                    Ok(sub_type) => match sub_type {
                        DevicePathHardwareType::Pci if node_data.len() == 2 => {
                            let func = node_data[0];
                            let dev = node_data[1];
                            write!(s, "Pci(0x{dev:X},0x{func:X})")
                        }
                        _ => write!(s, "{path_type:?} {sub_type:?} {node_data:X?}"),
                    },
                    Err(()) => write!(s, "{:?} 0x{:02X} {:X?}", path_type, node.SubType, node_data),
                },
                DevicePathType::Acpi => match DevicePathAcpiType::try_from(node.SubType) {
                    Ok(sub_type) => match sub_type {
                        DevicePathAcpiType::Acpi if node_data.len() == 8 => {
                            let hid = read_u32(0);
                            let uid = read_u32(4);
                            if hid & 0xFFFF == 0x41D0 {
                                write!(s, "Acpi(PNP{:04X},0x{:X})", hid >> 16, uid)
                            } else {
                                write!(s, "Acpi(0x{hid:08X},0x{uid:X})")
                            }
                        }
                        _ => write!(s, "{path_type:?} {sub_type:?} {node_data:X?}"),
                    },
                    Err(()) => write!(s, "{:?} 0x{:02X} {:X?}", path_type, node.SubType, node_data),
                },
                DevicePathType::Messaging => {
                    match DevicePathMessagingType::try_from(node.SubType) {
                        Ok(sub_type) => match sub_type {
                            DevicePathMessagingType::Sata if node_data.len() == 6 => {
                                let hba_port = read_u16(0);
                                let multiplier_port = read_u16(2);
                                let logical_unit = read_u16(4);
                                if multiplier_port & (1 << 15) != 0 {
                                    write!(s, "Sata(0x{hba_port:X},0x{logical_unit:X})")
                                } else {
                                    write!(
                                        s,
                                        "Sata(0x{hba_port:X},0x{multiplier_port:X},0x{logical_unit:X})"
                                    )
                                }
                            }
                            DevicePathMessagingType::Usb if node_data.len() == 2 => {
                                let port = node_data[0];
                                let iface = node_data[1];
                                write!(s, "Usb(0x{port:X},0x{iface:X})")
                            }
                            DevicePathMessagingType::Nvme if node_data.len() == 12 => {
                                let nsid = read_u32(0);
                                let eui = &node_data[4..];
                                if eui == [0, 0, 0, 0, 0, 0, 0, 0] {
                                    write!(s, "NVMe(0x{nsid:X})")
                                } else {
                                    write!(
                                        s,
                                        "NVMe(0x{:X},{:02X}-{:02X}-{:02X}-{:02X}-{:02X}-{:02X}-{:02X}-{:02X})",
                                        nsid,
                                        eui[0],
                                        eui[1],
                                        eui[2],
                                        eui[3],
                                        eui[4],
                                        eui[5],
                                        eui[6],
                                        eui[7],
                                    )
                                }
                            }
                            DevicePathMessagingType::Mac
                                if node_data.len() == 33 && node_data[32] == 0
                                    || node_data[32] == 1 =>
                            {
                                write!(
                                    s,
                                    "Mac({:02x}{:02x}{:02x}{:02x}{:02x}{:02x},{:#02x})",
                                    node_data[0],
                                    node_data[1],
                                    node_data[2],
                                    node_data[3],
                                    node_data[4],
                                    node_data[5],
                                    node_data[32],
                                )
                            }
                            _ => write!(s, "{path_type:?} {sub_type:?} {node_data:X?}"),
                        },
                        Err(()) => {
                            write!(s, "{:?} 0x{:02X} {:X?}", path_type, node.SubType, node_data)
                        }
                    }
                }
                DevicePathType::Media => match DevicePathMediaType::try_from(node.SubType) {
                    Ok(sub_type) => {
                        match sub_type {
                            DevicePathMediaType::Harddrive
                                if node_data.len() == mem::size_of::<DevicePathHarddrive>() =>
                            {
                                let harddrive = unsafe {
                                    ptr::read(node_data.as_ptr() as *const DevicePathHarddrive)
                                };
                                let partition_number = unsafe {
                                    ptr::read_unaligned(ptr::addr_of!(harddrive.partition_number))
                                };
                                match harddrive.signature_type {
                                    1 => {
                                        let id = unsafe {
                                            ptr::read(harddrive.partition_signature.as_ptr()
                                                as *const u32)
                                        };
                                        write!(s, "HD(0x{partition_number:X},MBR,0x{id:X})")
                                    }
                                    2 => {
                                        let guid = unsafe {
                                            ptr::read(harddrive.partition_signature.as_ptr()
                                                as *const Guid)
                                        };
                                        write!(
                                            s,
                                            "HD(0x{:X},GPT,{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X})",
                                            partition_number,
                                            guid.0,
                                            guid.1,
                                            guid.2,
                                            guid.3[0],
                                            guid.3[1],
                                            guid.3[2],
                                            guid.3[3],
                                            guid.3[4],
                                            guid.3[5],
                                            guid.3[6],
                                            guid.3[7],
                                        )
                                    }
                                    _ => {
                                        write!(
                                            s,
                                            "HD(0x{:X},0x{:X},{:X?})",
                                            partition_number,
                                            harddrive.signature_type,
                                            harddrive.partition_signature
                                        )
                                    }
                                }
                            }
                            DevicePathMediaType::Filepath => {
                                for chunk in node_data.chunks_exact(2) {
                                    let data = (chunk[0] as u16) | (chunk[1] as u16) << 8;
                                    match unsafe { char::from_u32_unchecked(data as u32) } {
                                        '\\' => s.push('/'),
                                        c => s.push(c),
                                    }
                                }
                                Ok(())
                            }
                            _ => write!(s, "{path_type:?} {sub_type:?} {node_data:X?}"),
                        }
                    }
                    Err(()) => write!(s, "{:?} 0x{:02X} {:X?}", path_type, node.SubType, node_data),
                },
                DevicePathType::Bbs => match DevicePathBbsType::try_from(node.SubType) {
                    Ok(sub_type) => write!(s, "{path_type:?} {sub_type:?} {node_data:X?}"),
                    Err(()) => write!(s, "{:?} 0x{:02X} {:X?}", path_type, node.SubType, node_data),
                },
                DevicePathType::End => match DevicePathEndType::try_from(node.SubType) {
                    Ok(sub_type) => write!(s, "{path_type:?} {sub_type:?} {node_data:X?}"),
                    Err(()) => write!(s, "{:?} 0x{:02X} {:X?}", path_type, node.SubType, node_data),
                },
            },
            Err(()) => {
                write!(
                    s,
                    "0x{:02X} 0x{:02X} {:X?}",
                    node.Type, node.SubType, node_data
                )
            }
        };
    }
    s
}

pub struct DevicePathProtocol(pub &'static mut DevicePath);

impl Protocol<DevicePath> for DevicePathProtocol {
    fn guid() -> Guid {
        DevicePath::GUID
    }

    fn new(inner: &'static mut DevicePath) -> Self {
        Self(inner)
    }
}

pub struct DevicePathIter<'a> {
    device_path: &'a DevicePath,
    node_ptr: *const DevicePath,
}

impl<'a> DevicePathIter<'a> {
    pub fn new(device_path: &'a DevicePath) -> Self {
        Self {
            device_path,
            node_ptr: device_path as *const DevicePath,
        }
    }
}

impl<'a> Iterator for DevicePathIter<'a> {
    type Item = (&'a DevicePath, &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        let node = unsafe { &*self.node_ptr };

        if node.Type == DevicePathType::End as u8 {
            return None;
        }

        let node_data = unsafe {
            slice::from_raw_parts(
                self.node_ptr.add(1) as *mut u8,
                node.Length.saturating_sub(4) as usize,
            )
        };

        self.node_ptr = (self.node_ptr as usize + node.Length as usize) as *const DevicePath;

        Some((node, node_data))
    }
}
