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
/// Some(true): raw/TRNG entropy, may be credited. Some(false): the protocol's default algorithm,
/// of unknown quality (edk2-nvidia falls back to a timer based generator), mixed in but never credited.
pub fn firmware_random(out: &mut [u8]) -> Option<bool> {
    if smccc_probe(out) {
        return Some(true);
    }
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
        Some(true)
    } else {
        println!("RNG: raw algorithm not available ({:?})", status);
        // Default algorithm (NULL GUID pointer): extra mix-in only, never counted as entropy.
        let status =
            unsafe { ((*rng).get_rng)(rng, core::ptr::null(), out.len(), out.as_mut_ptr()) };
        if status == Status::SUCCESS {
            println!("RNG: {} bytes from the default algorithm (not credited)", out.len());
            Some(false)
        } else {
            println!("RNG: default algorithm failed ({:?})", status);
            None
        }
    }
}


/// One SMCCC call over the SMC conduit (UEFI runs at EL2 or EL1 with EL3 firmware below it).
/// Returns x0..x3. An unknown function id answers -1 (NOT_SUPPORTED) in x0.
#[cfg(target_arch = "aarch64")]
fn smc(func: u32, a1: u64, a2: u64, a3: u64) -> [u64; 4] {
    let (mut x0, mut x1, mut x2, mut x3) = (func as u64, a1, a2, a3);
    unsafe {
        core::arch::asm!(
            "smc #0",
            inout("x0") x0, inout("x1") x1, inout("x2") x2, inout("x3") x3,
            lateout("x4") _, lateout("x5") _, lateout("x6") _, lateout("x7") _,
            lateout("x8") _, lateout("x9") _, lateout("x10") _, lateout("x11") _,
            lateout("x12") _, lateout("x13") _, lateout("x14") _, lateout("x15") _,
            lateout("x16") _, lateout("x17") _,
            options(nostack)
        );
    }
    [x0, x1, x2, x3]
}

/// Probe the Arm firmware services (PSCI, SMCCC, TRNG), print what answers, and if the Arm TRNG
/// service (DEN0098) is there, fill `out` from TRNG_RND64. Entropy bytes are never printed.
#[cfg(target_arch = "aarch64")]
pub fn smccc_probe(out: &mut [u8]) -> bool {
    const PSCI_VERSION: u32 = 0x8400_0000;
    const PSCI_FEATURES: u32 = 0x8400_000a;
    const SMCCC_VERSION: u32 = 0x8000_0000;
    const TRNG_VERSION: u32 = 0x8400_0050;
    const TRNG_FEATURES: u32 = 0x8400_0051;
    const TRNG_GET_UUID: u32 = 0x8400_0052;
    const TRNG_RND64: u32 = 0xc400_0053;
    let w = |r: [u64; 4]| r[0] as u32 as i32; // status/version is a 32-bit signed value
    println!("RNG: smccc PSCI_VERSION {:#x}", w(smc(PSCI_VERSION, 0, 0, 0)));
    println!(
        "RNG: smccc PSCI_FEATURES(SMCCC_VERSION) {:#x}",
        w(smc(PSCI_FEATURES, SMCCC_VERSION as u64, 0, 0))
    );
    println!("RNG: smccc SMCCC_VERSION {:#x}", w(smc(SMCCC_VERSION, 0, 0, 0)));
    let tv = w(smc(TRNG_VERSION, 0, 0, 0));
    println!("RNG: smccc TRNG_VERSION {:#x} ({})", tv, if tv < 0 { "not supported" } else { "present" });
    println!(
        "RNG: smccc TRNG_FEATURES(TRNG_RND64) {:#x}",
        w(smc(TRNG_FEATURES, TRNG_RND64 as u64, 0, 0))
    );
    let u = smc(TRNG_GET_UUID, 0, 0, 0);
    println!("RNG: smccc TRNG_GET_UUID {:#x} {:#x} {:#x} {:#x}", u[0] as u32, u[1] as u32, u[2] as u32, u[3] as u32);
    if tv < 0 {
        return false;
    }
    let mut got = 0;
    while got < out.len() {
        let r = smc(TRNG_RND64, 192, 0, 0);
        if r[0] as u32 as i32 != 0 {
            println!("RNG: smccc TRNG_RND64 failed {:#x}", r[0] as u32);
            return false;
        }
        for v in &r[1..4] {
            for b in v.to_le_bytes() {
                if got < out.len() {
                    out[got] = b;
                    got += 1;
                }
            }
        }
    }
    println!("RNG: smccc TRNG gave {} bytes", got);
    true
}

#[cfg(not(target_arch = "aarch64"))]
pub fn smccc_probe(_out: &mut [u8]) -> bool {
    false
}
