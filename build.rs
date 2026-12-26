//! Generates the per-build bootloader ID (OxAIde-OS/bootloader#4): `<git short hash>-<random uuid>`, the same
//! format as the kernel's KERNEL_BUILD_ID, new on every build.
use std::{io::Read, process::Command};

fn build_id() -> String {
    let mut b = [0u8; 16];
    let mut ok = false;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        ok = f.read_exact(&mut b).is_ok();
    }
    if !ok {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b.copy_from_slice(&t.to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    );
    let git = Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "nogit".into());
    format!("{git}-{uuid}")
}

fn main() {
    // a path that never exists: the script runs on every build, so every build gets a fresh ID
    println!("cargo::rerun-if-changed=build-id.always-rerun");
    // Also rerun when the sources or the git state change, and on a build nonce: the ID must change whenever the
    // binary is rebuilt, even where the always-rerun path above is not enough (a branch switch left a stale ID).
    println!("cargo::rerun-if-changed=src");
    if let Ok(o) = Command::new("git").args(["rev-parse", "--git-dir"]).output() {
        if o.status.success() {
            let d = String::from_utf8_lossy(&o.stdout).trim().to_string();
            println!("cargo::rerun-if-changed={d}/HEAD");
            println!("cargo::rerun-if-changed={d}/index");
        }
    }
    println!("cargo::rerun-if-env-changed=BL_BUILD_NONCE");
    println!("cargo::rustc-env=BL_BUILD_ID={}", build_id());
}
