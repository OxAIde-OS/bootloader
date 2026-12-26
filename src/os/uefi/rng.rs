//! Entropy from the firmware: EFI_RNG_PROTOCOL (UEFI specification, section 37.5), if the
//! platform provides one. The caller passes the bytes on to the kernel's userspace (randd)
//! before ExitBootServices.
//!
//! Only the "raw entropy" algorithm (EFI_RNG_ALGORITHM_RAW) is accepted. edk2-nvidia's RngLib
//! (BSD-2-Clause-Patent) reports that algorithm only when it is backed by the Arm TRNG firmware
//! service, and otherwise falls back to a timer based generator it labels "unsafe"; the default
//! algorithm of the protocol could be either, so it is never used.

use uefi::{
    guid::{Guid, RNG_ALGORITHM_RAW, RNG_PROTOCOL_GUID},
    status::Status,
};

/// EFI_RNG_PROTOCOL: GetInfo, GetRNG.
#[repr(C)]
struct EfiRng {
    get_info: extern "efiapi" fn(
        this: *mut EfiRng,
        list_size: *mut usize,
        list: *mut Guid,
    ) -> Status,
    get_rng: extern "efiapi" fn(
        this: *mut EfiRng,
        algorithm: *const Guid,
        length: usize,
        value: *mut u8,
    ) -> Status,
}

/// Fill `out` from the firmware's raw-entropy source. None if there is no protocol, no raw
/// algorithm or the call fails (nothing is used then).
pub fn firmware_random(out: &mut [u8]) -> Option<()> {
    let mut interface = 0usize;
    let status =
        (std::system_table().BootServices.LocateProtocol)(&RNG_PROTOCOL_GUID, 0, &mut interface);
    if status != Status::SUCCESS || interface == 0 {
        println!("RNG: no EFI_RNG_PROTOCOL ({:?})", status);
        return None;
    }
    let rng = interface as *mut EfiRng;
    // Diagnostics: the algorithms the firmware offers.
    let mut list = [Guid(0, 0, 0, [0; 8]); 8];
    let mut size = core::mem::size_of_val(&list);
    let status = unsafe { ((*rng).get_info)(rng, &mut size, list.as_mut_ptr()) };
    println!(
        "RNG: GetInfo {:?}, {} algorithm(s): {:x?}",
        status,
        size / core::mem::size_of::<Guid>(),
        &list[..(size / core::mem::size_of::<Guid>()).min(list.len())]
    );
    let status =
        unsafe { ((*rng).get_rng)(rng, &RNG_ALGORITHM_RAW, out.len(), out.as_mut_ptr()) };
    if status == Status::SUCCESS {
        println!("RNG: {} bytes of raw entropy", out.len());
        Some(())
    } else {
        println!("RNG: raw algorithm not available ({:?})", status);
        None
    }
}
