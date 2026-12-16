use alloc::vec::Vec;
use core::slice;
use redoxfs::{BLOCK_SIZE, Disk, RECORD_SIZE};
use std::proto::Protocol;
use syscall::{EINVAL, EIO, Error, Result};
use uefi::block_io::BlockIo as UefiBlockIo;
use uefi::guid::Guid;

pub enum DiskOrFileEfi {
    Disk(DiskEfi),
    File(Vec<u8>),
}

impl redoxfs::Disk for DiskOrFileEfi {
    unsafe fn read_at(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
        unsafe {
            match self {
                DiskOrFileEfi::Disk(disk_efi) => disk_efi.read_at(block, buffer),
                DiskOrFileEfi::File(data) => {
                    buffer.copy_from_slice(
                        &data[(block * redoxfs::BLOCK_SIZE) as usize
                            ..(block * redoxfs::BLOCK_SIZE) as usize + buffer.len()],
                    );
                    Ok(buffer.len())
                }
            }
        }
    }

    unsafe fn write_at(&mut self, _block: u64, _buffer: &[u8]) -> syscall::Result<usize> {
        // The bootloader never writes; fail the operation instead of panicking
        Err(syscall::Error::new(syscall::EIO))
    }

    fn size(&mut self) -> syscall::Result<u64> {
        unreachable!()
    }
}

/// A partition's whole-disk parent: partition reads go through the parent's
/// BlockIo with an absolute offset, instead of through the firmware's
/// partition layer (see device.rs).
#[derive(Clone, Copy)]
pub struct ParentDisk {
    pub io: *mut UefiBlockIo,
    /// Partition start in bytes from the start of the parent disk.
    pub start_bytes: u64,
}

pub struct DiskEfi(pub &'static mut UefiBlockIo, &'static mut [u8], pub Option<ParentDisk>);

impl Protocol<UefiBlockIo> for DiskEfi {
    fn guid() -> Guid {
        UefiBlockIo::GUID
    }

    fn new(inner: &'static mut UefiBlockIo) -> Self {
        // Hack to get aligned buffer
        let block = unsafe {
            let ptr = super::alloc_zeroed_page_aligned_low(RECORD_SIZE as usize);
            slice::from_raw_parts_mut(ptr, RECORD_SIZE as usize)
        };

        Self(inner, block, None)
    }
}

impl DiskEfi {
    /// Read through the parent disk's BlockIo: absolute byte offset, always
    /// into the (low, page-aligned) bounce buffer, in whole media blocks.
    unsafe fn read_via_parent(
        &mut self,
        parent: ParentDisk,
        block: u64,
        buffer: &mut [u8],
    ) -> Result<usize> {
        unsafe {
            let io = &mut *parent.io;
            let bs = io.Media.BlockSize as u64;
            let mut byte = parent.start_bytes + block * BLOCK_SIZE;
            let mut done = 0usize;
            while done < buffer.len() {
                // Start on a media block boundary, read whole blocks.
                let skip = (byte % bs) as usize;
                let lba = byte / bs;
                let want = buffer.len() - done;
                let max_chunk = (self.1.len() / bs as usize) * bs as usize;
                let len = (skip + want).div_ceil(bs as usize) * bs as usize;
                let len = len.min(max_chunk);
                if len == 0 {
                    return Err(Error::new(EINVAL));
                }
                static TRACE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(4);
                let trace = TRACE
                    .fetch_update(core::sync::atomic::Ordering::Relaxed, core::sync::atomic::Ordering::Relaxed, |n| n.checked_sub(1))
                    .is_ok();
                if trace {
                    println!("     parent read lba {} len {:#x} buf {:p}", lba, len, self.1.as_ptr());
                }
                let status = (io.ReadBlocks)(io, io.Media.MediaId, lba, len, self.1.as_mut_ptr());
                if trace {
                    println!("     read status {:?}", status);
                }
                if !status.is_success() {
                    println!("DiskEfi::read_at (parent) lba {} failed: {:?}", lba, status);
                    return Err(Error::new(EIO));
                }
                let n = (len - skip).min(want);
                buffer[done..done + n].copy_from_slice(&self.1[skip..skip + n]);
                done += n;
                byte += n as u64;
            }
            Ok(buffer.len())
        }
    }
}

impl Disk for DiskEfi {
    unsafe fn read_at(&mut self, block: u64, buffer: &mut [u8]) -> Result<usize> {
        unsafe {
            // Optimization for live disks
            if let Some(live) = crate::LIVE_OPT {
                if block >= live.0 {
                    let start = ((block - live.0) * BLOCK_SIZE) as usize;
                    let end = start + buffer.len();
                    if end <= live.1.len() {
                        buffer.copy_from_slice(&live.1[start..end]);
                        return Ok(buffer.len());
                    }
                }
            }

            if let Some(parent) = self.2 {
                return self.read_via_parent(parent, block, buffer);
            }

            // Use aligned buffer if necessary
            let mut ptr = buffer.as_mut_ptr();
            // Always read through the page-aligned buffer when the read fits:
            // the Raspberry Pi 4 UEFI firmware reports IoAlign 0 on its SD
            // partitions but took a synchronous exception inside ReadBlocks
            // when handed a heap buffer (0x...f8, 8-byte aligned).
            if buffer.len() <= self.1.len() {
                ptr = self.1.as_mut_ptr();
            } else if self.0.Media.IoAlign != 0 {
                if (ptr as usize) % (self.0.Media.IoAlign as usize) != 0 {
                    if buffer.len() <= self.1.len() {
                        ptr = self.1.as_mut_ptr();
                    } else {
                        println!(
                            "DiskEfi::read_at 0x{:X} requires alignment, ptr = 0x{:p}, len = 0x{:x}",
                            block,
                            ptr,
                            buffer.len()
                        );
                        return Err(Error::new(EINVAL));
                    }
                }
            }

            let block_size = self.0.Media.BlockSize as u64;
            let lba = block * BLOCK_SIZE / block_size;

            // The first reads only: enough to see a hang/crash in the RedoxFS
            // search on screen without slowing the kernel/initfs load.
            static TRACE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(4);
            let trace = TRACE
                .fetch_update(core::sync::atomic::Ordering::Relaxed, core::sync::atomic::Ordering::Relaxed, |n| n.checked_sub(1))
                .is_ok();
            if trace {
                println!("     read block {} lba {} len {:#x} buf {:p}", block, lba, buffer.len(), ptr);
            }
            let status = (self.0.ReadBlocks)(self.0, self.0.Media.MediaId, lba, buffer.len(), ptr);
            if trace {
                println!("     read status {:?}", status);
            }
            match status {
                status if status.is_success() => {
                    // Copy to original buffer if using aligned buffer
                    if ptr != buffer.as_mut_ptr() {
                        let (left, _) = self.1.split_at(buffer.len());
                        buffer.copy_from_slice(left);
                    }
                    Ok(buffer.len())
                }
                err => {
                    println!("DiskEfi::read_at 0x{:X} failed: {:?}", block, err);
                    Err(Error::new(EIO))
                }
            }
        }
    }

    unsafe fn write_at(&mut self, block: u64, _buffer: &[u8]) -> Result<usize> {
        println!("DiskEfi::write_at 0x{:X} not implemented", block);
        Err(Error::new(EIO))
    }

    fn size(&mut self) -> Result<u64> {
        println!("DiskEfi::size not implemented");
        Err(Error::new(EIO))
    }
}
