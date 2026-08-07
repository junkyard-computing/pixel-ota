// SPDX-License-Identifier: Apache-2.0
//
// pixel-ota: online A/B updates for a Pixel (Tensor) running Linux — the userspace analog of
// Android's update_engine. Flashes the inactive slot's boot chain from local images, then
// switches to it via `pixel-bootctl` (the boot_control primitive). No fastboot, no host PC.
//
// Scope: kernel/boot-image A/B (boot, vendor_boot, dtbo, vbmeta*, pvmfw, ...). rootfs (`super`)
// is a single non-slotted partition = the live root, so rootfs A/B is handled separately.

mod bootctl;
mod flash;
mod rootfs;
mod slot;
mod update;

use std::io;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "pixel-ota", about = "Online A/B updates for Pixel-on-Linux")]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the current slot and the inactive target slot.
    Status,
    /// Commit the running slot after a confirmed-good boot (`pixel-bootctl mark-successful`).
    /// Run this once the updated slot is verified healthy; until then it rolls back on failure.
    Confirm,
    /// Flash the inactive slot's boot chain from an image directory, then switch to it.
    Update {
        /// Directory containing <partition>.img files (boot.img, vendor_boot.img, ...).
        image_dir: PathBuf,
        /// Override the target slot (default: the inactive slot).
        #[arg(long)]
        slot: Option<char>,
        /// Validate and report without writing or switching.
        #[arg(long)]
        dry_run: bool,
        /// Flash the inactive slot but do not change the active slot.
        #[arg(long)]
        no_switch: bool,
    },
    /// Reflash the live rootfs in place. Targets the active slot's half of `super` on a
    /// rootfs-A/B image (rollback rides the boot slot), or the whole partition on a
    /// single-rootfs image (destructive, rollback-free). Run as root.
    FlashRootfs {
        /// rootfs image to write (raw filesystem image, must fit the target).
        image: PathBuf,
        /// Override the rootfs device. Default: /dev/mapper/rootfs when the running system
        /// booted from a mapped A/B slot, else /dev/disk/by-partlabel/super.
        #[arg(long)]
        root_dev: Option<PathBuf>,
        /// Static busybox to stage into the initramfs.
        #[arg(long, default_value = rootfs::BUSYBOX_DEFAULT)]
        busybox: PathBuf,
        /// Max image size as a percent of total RAM (image is staged in tmpfs).
        #[arg(long, default_value_t = 60)]
        ram_budget_pct: u8,
        /// Image already lives on a persistent partition (e.g. userdata mount): mount + dd from
        /// it in the shutdown initramfs instead of copying into RAM. For full-partition images.
        #[arg(long)]
        staged: bool,
        /// Validate and print the generated shutdown script without staging or rebooting.
        #[arg(long)]
        dry_run: bool,
        /// Arm the flash but don't reboot; it runs on your next reboot.
        #[arg(long)]
        no_reboot: bool,
    },
}

/// Resolve the running slot. Prefer the kernel's `androidboot.slot_suffix` (fast, no dependency,
/// works on Android/fleet images); when that is absent — a mainline boot image carries no Android
/// bootconfig, so neither /proc/cmdline nor /proc/bootconfig has it — fall back to the boot_control
/// primitive (`pixel-bootctl current-slot`). This is what makes an on-device OTA possible from a
/// mainline boot without UART.
fn resolve_current_slot() -> io::Result<usize> {
    match slot::current() {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let s = bootctl::current_slot()?;
            eprintln!(
                "note: no androidboot.slot_suffix; current slot {} via `pixel-bootctl current-slot`",
                slot::letter(s).to_ascii_uppercase()
            );
            Ok(s)
        }
        Err(e) => Err(e),
    }
}

fn target_slot(current: usize, override_letter: Option<char>) -> io::Result<usize> {
    match override_letter {
        None => Ok(slot::inactive(current)),
        Some(c) => match c.to_ascii_lowercase() {
            'a' => Ok(0),
            'b' => Ok(1),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "slot must be a or b",
            )),
        },
    }
}

fn cmd_status() -> io::Result<()> {
    let current = resolve_current_slot()?;
    println!(
        "current slot:  {}",
        slot::letter(current).to_ascii_uppercase()
    );
    println!(
        "inactive slot: {}",
        slot::letter(slot::inactive(current)).to_ascii_uppercase()
    );
    Ok(())
}

fn cmd_update(
    dir: &std::path::Path,
    slot_override: Option<char>,
    dry_run: bool,
    no_switch: bool,
) -> io::Result<()> {
    let current = resolve_current_slot()?;
    let target = target_slot(current, slot_override)?;
    let plan = update::plan(dir, current, target)?;
    update::run(&plan, dry_run, no_switch)
}

fn main() -> io::Result<()> {
    match Args::parse().cmd {
        Cmd::Status => cmd_status()?,
        Cmd::Confirm => {
            bootctl::mark_successful()?;
            println!("running slot marked successful — committed, no rollback.");
        }
        Cmd::Update {
            image_dir,
            slot,
            dry_run,
            no_switch,
        } => {
            cmd_update(&image_dir, slot, dry_run, no_switch)?;
        }
        Cmd::FlashRootfs {
            image,
            root_dev,
            busybox,
            ram_budget_pct,
            staged,
            dry_run,
            no_reboot,
        } => {
            // The default target depends on how big the image is: one that fits a
            // mapped A/B half is an in-layout upgrade, anything larger is a
            // whole-partition image (migration/restructure). Same rule the dracut
            // hook uses.
            let dev = match root_dev {
                Some(d) => d,
                None => {
                    let len = flash::device_size(&image)?;
                    rootfs::default_root_dev(len)
                }
            };
            rootfs::run(
                &image,
                &dev,
                &busybox,
                ram_budget_pct,
                staged,
                dry_run,
                no_reboot,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_defaults_to_inactive() {
        assert_eq!(target_slot(0, None).unwrap(), 1);
        assert_eq!(target_slot(1, None).unwrap(), 0);
    }

    #[test]
    fn target_override() {
        assert_eq!(target_slot(0, Some('A')).unwrap(), 0);
        assert_eq!(target_slot(0, Some('b')).unwrap(), 1);
        assert!(target_slot(0, Some('z')).is_err());
    }
}
