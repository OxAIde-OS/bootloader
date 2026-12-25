# Try-boot id from build IDs

`usr/lib/boot/{kernel,initfs}.try` are started once; the attempt is counted in the UEFI variable `RedoxBootTry`,
keyed by an id. The id used to be derived from the two file sizes only, so two different builds of equal size
looked like the same attempt (the second one was refused after the first had been tried without promotion).

Now the id is derived from the build IDs embedded in the files:

* kernel: the string `KBUILDID=<id>` in the ELF image (kernel `sys/build_id.rs`);
* initfs: the file `etc/build_id` inside the initfs image (base `Makefile`), found by walking the initfs index
  (header, inode table, directory entries) so that only a few pages are read.

A file without a build ID contributes its size, as before; with no build IDs at all the id is exactly the old one.
`BOOT_TRY_DIAG` in `/scheme/sys/env` gets two more fields:

    BOOT_TRY_DIAG=k=<size> i=<size> kid=<kernel build id or -> iid=<initfs build id or -> id=... stored=... get=... set=... active=...

Effect on a boot right after the bootloader update: an attempt that was recorded under the old (size) id does not
match the new id, so it counts as a new attempt. At worst one extra try of a staged file happens once.

## ESP install and rollback (only with the person who owns the machine present)

1. Mount the EFI system partition from another OS or live environment. The loader is the file the firmware boots
   (`redox_x64.efi`, and the live variant if used) in the Redox directory of the ESP.
2. Back up first, on the ESP itself, and record the checksums:
   `cp redox_x64.efi redox_x64.efi.bak && md5sum redox_x64.efi redox_x64.efi.bak`.
3. Copy the new `bootloader.efi` over `redox_x64.efi` (and `bootloader-live.efi` over the live one), verify the
   checksum of the copy against the build, `sync`, unmount.
4. Boot once without any `.try` file staged and check that `BOOT_TRY_DIAG` has the new `kid=`/`iid=` fields.
5. Rollback: mount the ESP again and `cp redox_x64.efi.bak redox_x64.efi` (same for the live loader). If the machine
   no longer boots, use the firmware boot menu to start the other OS, then do the same.

The loader is a single file; the RedoxFS contents (kernel, initfs, `.try` files) are not touched by the install or
the rollback.
