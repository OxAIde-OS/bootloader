use core::{arch::asm, fmt::Write, mem, slice};
use uefi::status::Result;

use crate::{
    KernelArgs,
    arch::{ENTRY_ADDRESS_MASK, PAGE_ENTRIES, PF_PRESENT, PF_TABLE, PHYS_OFFSET},
    logger::LOGGER,
};

use super::super::{OsEfi, memory_map::memory_map};

unsafe fn dump_page_tables(table_phys: u64, table_virt: u64, table_level: u64) {
    unsafe {
        let entries = slice::from_raw_parts(table_phys as *const u64, PAGE_ENTRIES);
        for (i, entry) in entries.iter().enumerate() {
            let phys = entry & ENTRY_ADDRESS_MASK;
            let flags = entry & !ENTRY_ADDRESS_MASK;
            if flags & PF_PRESENT == 0 {
                continue;
            }
            let mut shift = 39u64;
            for _ in 0..table_level {
                shift -= 9;
                print!("\t");
            }
            let virt = table_virt + (i as u64) << shift;
            println!(
                "index {} virt {:#x}: phys {:#x} flags {:#x}",
                i, virt, phys, flags
            );
            if table_level < 3 && flags & PF_TABLE == PF_TABLE {
                dump_page_tables(phys, virt, table_level + 1);
            }
        }
    }
}


/// Clean and invalidate every data/unified cache level up to the Level of
/// Coherency by set/way, then invalidate the instruction caches. Used right
/// before the bootloader turns the EL1 MMU off (or drops from EL2 to an EL1
/// whose MMU is off): everything written so far with caches on (page tables,
/// kernel image, initfs, the stack the code after the switch reloads from)
/// must be in RAM, and no stale lines may survive. Firmware running with
/// caches enabled (U-Boot at EL2 on real boards) otherwise leaves the kernel
/// and the page tables only in the cache; QEMU does not model caches.
/// Algorithm per the Arm ARM (DC CISW over CLIDR_EL1/CCSIDR_EL1).
/// Clobbers x0-x11.
macro_rules! dcache_clean_invalidate_all_asm {
    () => {
        "
        dsb sy
        mrs x0, clidr_el1
        and x3, x0, #0x07000000
        lsr x3, x3, #23
        cbz x3, 15f
        mov x10, #0
    10:
        add x2, x10, x10, lsr #1
        lsr x1, x0, x2
        and x1, x1, #7
        cmp x1, #2
        b.lt 14f
        msr csselr_el1, x10
        isb
        mrs x1, ccsidr_el1
        and x2, x1, #7
        add x2, x2, #4
        mov x4, #0x3ff
        and x4, x4, x1, lsr #3
        clz w5, w4
        mov x7, #0x7fff
        and x7, x7, x1, lsr #13
    11:
        mov x9, x4
    12:
        lsl x6, x9, x5
        orr x11, x10, x6
        lsl x6, x7, x2
        orr x11, x11, x6
        dc cisw, x11
        subs x9, x9, #1
        b.ge 12b
        subs x7, x7, #1
        b.ge 11b
    14:
        add x10, x10, #2
        cmp x3, x10
        b.gt 10b
    15:
        mov x10, #0
        msr csselr_el1, x10
        dsb sy
        ic iallu
        dsb sy
        isb
        "
    };
}

unsafe extern "C" fn kernel_entry(
    page_phys: usize,
    stack: u64,
    func: u64,
    args: *const KernelArgs,
) -> ! {
    unsafe {
        // Read memory map and exit boot services
        memory_map().exit_boot_services();

        let currentel: u64;
        asm!(
            "mrs {0}, currentel", // Read current exception level
            out(reg) currentel,
        );
        if currentel == (2 << 2) {
            // Need to drop from EL2 to EL1

            // Allow access to timers
            asm!(
                "mrs {0}, cnthctl_el2",
                "orr {0}, {0}, #0x3",
                "msr cnthctl_el2, {0}",
                "msr cntvoff_el2, xzr",
                out(reg) _
            );

            // Initialize ID registers
            asm!(
                "mrs {0}, midr_el1",
                "msr vpidr_el2, {0}",
                "mrs {0}, mpidr_el1",
                "msr vmpidr_el2, {0}",
                out(reg) _
            );

            // Disable traps
            asm!(
                "msr cptr_el2, {0}",
                "msr hstr_el2, xzr",
                in(reg) 0x33FF as u64
            );

            // Enable floating point
            asm!(
                "msr cpacr_el1, {0}",
                in(reg) (3 << 20) as u64
            );

            // Set EL1 system control register
            asm!(
                "msr sctlr_el1, {0}",
                in(reg) 0x30d00800 as u64
            );

            // Set EL1 stack and VBAR
            asm!(
                "mov {0}, sp",
                "msr sp_el1, {0}",
                "mrs {0}, vbar_el2",
                "msr vbar_el1, {0}",
                out(reg) _
            );

            // Configure execution state of EL1 as aarch64 and disable hypervisor call.
            asm!(
                "msr hcr_el2, {0}",
                in(reg) ((1u64 << 31) | (1u64 << 29)),
            );

            // Set saved program status register
            asm!(
                "msr spsr_el2, {0}",
                in(reg) 0x3C5 as u64
            );

            // Write back and drop all cached data, then switch to EL1 (its
            // MMU and caches are off until we enable them below).
            asm!(
                dcache_clean_invalidate_all_asm!(),
                "adr x12, 1f",
                "msr elr_el2, x12",
                "eret",
                "1:",
                out("x0") _, out("x1") _, out("x2") _, out("x3") _, out("x4") _,
                out("x5") _, out("x6") _, out("x7") _, out("x9") _, out("x10") _,
                out("x11") _, out("x12") _,
            );
        } else if currentel == (1 << 2) {
            // Already in EL1
        } else {
            //TODO: what to do if not EL2 or already EL1?
            loop {
                asm!("wfi");
            }
        }

        // Disable MMU (after writing back and dropping all cached data: with
        // the MMU off, accesses bypass the caches)
        asm!(
            dcache_clean_invalidate_all_asm!(),
            out("x0") _, out("x1") _, out("x2") _, out("x3") _, out("x4") _,
            out("x5") _, out("x6") _, out("x7") _, out("x9") _, out("x10") _,
            out("x11") _,
        );
        asm!(
            "mrs {0}, sctlr_el1", // Read system control register
            "bic {0}, {0}, 1", // Clear MMU enable bit
            "msr sctlr_el1, {0}", // Write system control register
            "isb", // Instruction sync barrier
            out(reg) _,
        );

        // Set MAIR
        // You can think about MAIRs as of an array with 8 elements each of 8 bits long.
        // You can store inside MAIRs up to 8 attributes sets and reffer them by the index 0..7 stored in INDX (AttrIndx) field of the table descriptor.
        // https://lowenware.com/blog/aarch64-mmu-programming/
        // https://developer.arm.com/documentation/102376/0200/Describing-memory-in-AArch64
        // https://developer.arm.com/documentation/ddi0595/2021-06/AArch64-Registers/MAIR-EL1--Memory-Attribute-Indirection-Register--EL1-
        // Attribute 0 (0xFF) - normal memory, caches are enabled
        // Attribute 1 (0x44) - normal memory, caches are disabled. Atomics wouldn't work here if memory doesn't support exclusive access (most real hardware don't)
        // Attribute 2 (0x00) - nGnRnE device memory, caches are disabled, gathering, re-ordering, and early write acknowledgement aren't allowed.
        // Attribute 3 (0xBB) - normal memory, write-through caches
        asm!(
            "msr mair_el1, {0}",
            in(reg) 0x0000_0000_BB00_44FF as u64, // MAIR: Device, Normal Non-Cache, Normal Write-Back, Normal Write-Through
        );

        // Set TCR
        asm!(
            "mrs {1}, id_aa64mmfr0_el1", // Read memory model feature register
            "bfi {0}, {1}, #32, #3",
            "msr tcr_el1, {0}", // Write translation control register
            "isb", // Instruction sync barrier
            in(reg) 0x10b5103510u64, // TCR: (TxSZ, ASID_16, TG1_4K, Cache Attrs, SH0/SH1=Inner Shareable, SMP Attrs)
            out(reg) _,
        );

        // Set page tables
        asm!(
            "dsb sy", // Data sync barrier
            "msr ttbr1_el1, {0}", // Set higher half page table
            "msr ttbr0_el1, {0}", // Set lower half page table
            "isb", // Instruction sync barrier
            "dsb ishst", // Data sync barrier, only for stores, and only for inner shareable domain
            "tlbi vmalle1is", // Invalidate TLB
            "dsb ish", // Dta sync bariar, only for inner shareable domain
            "isb", // Instruction sync barrier
            in(reg) page_phys,
        );

        // Enable MMU
        asm!(
            "mrs {2}, sctlr_el1", // Read system control register
            "bic {2}, {2}, {0}", // Clear bits
            "orr {2}, {2}, {1}", // Set bits
            "msr sctlr_el1, {2}", // Write system control register
            "isb", // Instruction sync barrier
            in(reg) 0x32802c2u64,  // Clear SCTLR bits: (EE, EOE, IESB, WXN, UMA, ITD, THEE, A)
            in(reg) 0x3485d13du64, // Set SCTLR bits: (LSMAOE, nTLSMD, UCI, SPAN, nTWW, nTWI, UCT, DZE, I, SED, SA0, SA, C, M, CP15BEN)
            out(reg) _,
        );

        // Set stack
        asm!("mov sp, {}", in(reg) stack);

        // Call kernel entry
        let entry_fn: extern "C" fn(*const KernelArgs) -> ! = mem::transmute(func);
        entry_fn(args);
    }
}

pub fn main() -> Result<()> {
    LOGGER.init();

    let mut os = OsEfi::new();

    // Disable cursor
    let _ = (os.st.ConsoleOut.EnableCursor)(os.st.ConsoleOut, false);

    let currentel: u64;
    unsafe {
        asm!(
            "mrs {0}, currentel", // Read current exception level
            out(reg) currentel,
        );
    }
    log::info!("Currently in EL{}", (currentel >> 2) & 3);

    let (page_phys, func, args) = crate::main(&mut os);

    unsafe {
        let stack = args.stack_base + args.stack_size + PHYS_OFFSET;

        // dump_page_tables(page_phys as _, 0, 0);

        println!(
            "kernel_entry({:#x}, {:#x}, {:#x}, {:p})",
            page_phys, stack, func, &args
        );
        println!("{:#x?}", args);

        kernel_entry(page_phys, stack, func, &args);
    }
}

pub fn disable_interrupts() {
    unsafe {
        asm!("msr daifset, #2");
    }
}
