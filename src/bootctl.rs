// Slot-switch + rollback are delegated to `pixel-bootctl` (the boot_control primitive), exactly
// as Android's update_engine delegates to bootctl. pixel-ota does NOT reimplement the UFS
// boot-LUN write; it calls the dedicated tool.

use std::io;
use std::process::Command;

use crate::slot;

const BOOTCTL_BIN: &str = "pixel-bootctl";

fn run(args: &[&str]) -> io::Result<()> {
    let status = Command::new(BOOTCTL_BIN).args(args).status().map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("failed to run `{BOOTCTL_BIN}` (is it installed/on PATH?): {e}"),
        )
    })?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "`{BOOTCTL_BIN} {}` exited with {status}",
            args.join(" ")
        )));
    }
    Ok(())
}

/// `pixel-bootctl set-active-slot <a|b>`. Rollback-safe: pixel-bootctl marks the slot active but
/// not successful, so a slot that never boots rolls back. Commit it with `mark_successful` after.
pub fn set_active_slot(slot: usize) -> io::Result<()> {
    run(&["set-active-slot", &slot::letter(slot).to_string()])
}

/// `pixel-bootctl mark-successful` — commit the running slot after a confirmed-good boot, so the
/// bootloader stops counting down its retry budget and won't roll back.
pub fn mark_successful() -> io::Result<()> {
    run(&["mark-successful"])
}

/// `pixel-bootctl current-slot` — the running slot via the boot_control primitive, used to
/// resolve the current slot when the kernel exposes no `androidboot.slot_suffix` (e.g. a mainline
/// boot image with no Android bootconfig; pixel-bootctl then reads the devinfo active flag).
/// Mirrors update_engine asking bootctl for the current slot instead of parsing the kernel cmdline.
pub fn current_slot() -> io::Result<usize> {
    let out = Command::new(BOOTCTL_BIN)
        .arg("current-slot")
        .output()
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("failed to run `{BOOTCTL_BIN}` (is it installed/on PATH?): {e}"),
            )
        })?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "`{BOOTCTL_BIN} current-slot` exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    match String::from_utf8_lossy(&out.stdout).trim() {
        "a" | "A" => Ok(0),
        "b" | "B" => Ok(1),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected `{BOOTCTL_BIN} current-slot` output: {other:?}"),
        )),
    }
}
