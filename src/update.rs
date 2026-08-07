// The OTA orchestration: flash the inactive slot's boot chain from a directory of images, then
// switch to it via pixel-bootctl. This is the kernel/boot-image A/B path; rootfs A/B is separate.

use std::fs;
use std::io;
use std::path::Path;

use crate::{bootctl, flash, slot};

#[derive(Debug)]
pub struct Plan {
    pub current: usize,
    pub target: usize,
    /// (image path, partition name, target device path)
    pub items: Vec<(std::path::PathBuf, &'static str, std::path::PathBuf)>,
    /// Inactive-slot `dtbo` device to **clear (UNMAP)** when the image set carries no `dtbo.img`.
    /// A mainline image ships no dtbo (its dtb is self-contained), so the target slot must be
    /// left with no overlay — otherwise a stale/factory dtbo there crashes the bootloader after
    /// the switch. `None` when a real `dtbo.img` is being flashed instead (e.g. AOSP track).
    pub clear_dtbo: Option<std::path::PathBuf>,
}

/// Build the flash plan from an image directory for a given target slot.
/// Refuses to target the currently-running slot.
pub fn plan(image_dir: &Path, current: usize, target: usize) -> io::Result<Plan> {
    if target == current {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to flash the active slot ({}); pixel-ota flashes the inactive slot",
                slot::letter(current)
            ),
        ));
    }
    let mut items = Vec::new();
    for entry in fs::read_dir(image_dir)? {
        let path = entry?.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(part) = flash::image_to_partition(fname) {
            let dev = slot::partition_path(part, target);
            items.push((path, part, dev));
        }
    }
    items.sort_by_key(|(_, part, _)| flash::BOOT_CHAIN.iter().position(|p| p == part));
    // If no dtbo.img is being flashed, the target slot's dtbo must be cleared (UNMAP), not left
    // as-is: a stale/factory overlay there is what crashes the felix bootloader after a switch.
    let clear_dtbo = if items.iter().any(|(_, part, _)| *part == "dtbo") {
        None
    } else {
        Some(slot::partition_path("dtbo", target))
    };
    Ok(Plan {
        current,
        target,
        items,
        clear_dtbo,
    })
}

/// Execute the update: flash the chain, then (unless `no_switch`) set the target slot active.
pub fn run(p: &Plan, dry_run: bool, no_switch: bool) -> io::Result<()> {
    if p.items.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no boot-chain images found in directory",
        ));
    }
    println!(
        "updating slot {} -> {} ({} image(s)){}",
        slot::letter(p.current),
        slot::letter(p.target),
        p.items.len(),
        if dry_run { " [dry-run]" } else { "" }
    );
    for (img, part, dev) in &p.items {
        if !dev.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("target device {} not found", dev.display()),
            ));
        }
        let n = flash::flash_image(img, dev, dry_run)?;
        println!(
            "  {} {} -> {} ({n} bytes)",
            if dry_run { "would flash" } else { "flashed" },
            part,
            dev.display()
        );
    }
    if let Some(dtbo_dev) = &p.clear_dtbo {
        if !dtbo_dev.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("target dtbo device {} not found", dtbo_dev.display()),
            ));
        }
        flash::discard_partition(dtbo_dev, dry_run)?;
        println!(
            "  {} dtbo -> {} (UNMAP; no dtbo.img, so the bootloader skips the overlay)",
            if dry_run { "would clear" } else { "cleared" },
            dtbo_dev.display()
        );
    }
    if no_switch {
        println!("--no-switch: leaving active slot unchanged");
        return Ok(());
    }
    if dry_run {
        println!(
            "would set active slot -> {} via pixel-bootctl (rollback-safe: active, not successful)",
            slot::letter(p.target)
        );
        return Ok(());
    }
    bootctl::set_active_slot(p.target)?;
    println!(
        "active slot set to {} (rollback-safe: marked active, NOT successful).",
        slot::letter(p.target)
    );
    println!(
        "reboot to apply. After a confirmed-good boot, run `pixel-ota confirm` (or let the \
         boot-success service) to commit it — otherwise the bootloader rolls back to {}.",
        slot::letter(p.current)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_active_slot() {
        let err = plan(Path::new("/nonexistent"), 0, 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn clears_dtbo_when_image_absent() {
        let dir = std::env::temp_dir().join("pixel-ota-test-nodtbo");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("boot.img"), b"x").unwrap();
        let p = plan(&dir, 0, 1).unwrap();
        assert!(
            p.clear_dtbo.is_some(),
            "no dtbo.img -> the inactive dtbo must be cleared"
        );
        assert!(p.items.iter().any(|(_, part, _)| *part == "boot"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_dtbo_when_image_present() {
        let dir = std::env::temp_dir().join("pixel-ota-test-withdtbo");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("boot.img"), b"x").unwrap();
        fs::write(dir.join("dtbo.img"), b"x").unwrap();
        let p = plan(&dir, 0, 1).unwrap();
        assert!(
            p.clear_dtbo.is_none(),
            "a real dtbo.img -> flash it, do not clear"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
