#[panic_handler]
pub fn panic(pi: &core::panic::PanicInfo) -> ! {
    print!("SETUP PANIC: {}", pi);

    // Bring-up aid (feature `panic_reset`): give the log ~10 s to be read, then cold-reset through
    // UEFI so the board falls back to its default boot instead of hanging until someone presses reset.
    #[cfg(feature = "panic_reset")]
    {
        let st = crate::system_table();
        println!("\nresetting in 10 s");
        for _ in 0..100 {
            (st.BootServices.Stall)(100_000);
        }
        (st.RuntimeServices.ResetSystem)(
            crate::uefi::reset::ResetType::Cold,
            crate::Status(0),
            0,
            core::ptr::null(),
        );
    }

    loop {}
}
