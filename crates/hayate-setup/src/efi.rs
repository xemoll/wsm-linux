//! Build an OpenCore boot disk: a FAT32 EFI System Partition containing an EFI
//! folder, optionally converted to qcow2 with `qemu-img`.

use crate::http::{find_tool, PendingFile};
use anyhow::{bail, Context, Result};
use fatfs::{format_volume, FileSystem, FormatVolumeOptions, FsOptions};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Size of the generated ESP. 64 MiB is plenty for OpenCore + kexts and well
/// above the FAT32 minimum.
pub const ESP_SIZE_BYTES: u64 = 64 * 1024 * 1024;

fn copy_file_to_fat(
    src: &Path,
    parent: &fatfs::Dir<'_, File>,
    name: &str,
    count: &mut usize,
) -> Result<()> {
    let mut input = File::open(src).with_context(|| format!("cannot open {}", src.display()))?;
    let mut output = parent
        .create_file(name)
        .with_context(|| format!("cannot create {name} on FAT image"))?;
    std::io::copy(&mut input, &mut output)
        .with_context(|| format!("cannot copy {}", src.display()))?;
    output
        .flush()
        .with_context(|| format!("cannot flush {name} on FAT image"))?;
    *count += 1;
    Ok(())
}

fn copy_dir_to_fat(src: &Path, dst: &fatfs::Dir<'_, File>, count: &mut usize) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(src)
        .with_context(|| format!("cannot read directory {}", src.display()))?
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("cannot list {}", src.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let raw_name = entry.file_name();
        // FAT long file names cannot contain these characters; also hide
        // macOS resource fork junk.
        let Some(name) = raw_name.to_str() else {
            bail!("file name is not UTF-8: {}", path.display());
        };
        if name.starts_with("._")
            || name == ".DS_Store"
            || name == ".Trashes"
            || name == ".fseventsd"
        {
            continue;
        }
        if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
            bail!("file name is not valid on FAT: {name}");
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            let sub = dst
                .create_dir(name)
                .with_context(|| format!("cannot create directory {name} on FAT image"))?;
            copy_dir_to_fat(&path, &sub, count)?;
        } else if meta.is_file() {
            copy_file_to_fat(&path, dst, name, count)?;
        } else {
            // Skip symlinks and special files; an EFI tree should contain only
            // regular files and directories.
            eprintln!("warning: skipping unsupported file {}", path.display());
        }
    }
    Ok(())
}

/// Resolve the EFI tree layout. Accepts either a directory containing `EFI/`
/// (e.g. an extracted OpenCore release) or a directory that *is* the EFI
/// folder (contains `OC/` and/or `BOOT/`).
fn resolve_efi_root(dir: &Path) -> Result<PathBuf> {
    if dir.join("EFI").is_dir() {
        Ok(dir.join("EFI"))
    } else if dir.join("OC").is_dir() || dir.join("BOOT").is_dir() {
        Ok(dir.to_path_buf())
    } else {
        bail!(
            "{} does not look like an OpenCore EFI tree (expected EFI/ or OC/ inside)",
            dir.display()
        );
    }
}

/// Create a FAT32 raw image at `raw_out` from an EFI directory. Returns the
/// number of files copied.
pub fn build_esp_raw(efi_dir: &Path, raw_out: &Path) -> Result<usize> {
    let efi_dir = efi_dir
        .canonicalize()
        .with_context(|| format!("cannot resolve EFI directory {}", efi_dir.display()))?;
    if !efi_dir.is_dir() {
        bail!("{} is not a directory", efi_dir.display());
    }
    let root = resolve_efi_root(&efi_dir)?;
    if !root.join("OC").is_dir() && !root.join("BOOT").is_dir() {
        bail!(
            "EFI tree in {} has neither OC/ nor BOOT/",
            efi_dir.display()
        );
    }
    if let Some(parent) = raw_out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pending = PendingFile::new(raw_out)?;
    let disk = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pending.0)
        .with_context(|| format!("cannot create {}", raw_out.display()))?;
    disk.set_len(ESP_SIZE_BYTES)?;
    let total_sectors = (ESP_SIZE_BYTES / 512) as u32;
    let opts = FormatVolumeOptions::new()
        .bytes_per_sector(512)
        .total_sectors(total_sectors)
        .bytes_per_cluster(4096)
        .fats(2)
        .volume_label(*b"HAYATE ESP ");
    format_volume(&disk, opts).context("failed to format FAT32 image")?;
    drop(disk);
    let file = File::options().read(true).write(true).open(&pending.0)?;
    let fs = FileSystem::new(file, FsOptions::new()).context("failed to open FAT32 image")?;
    let root_dir = fs.root_dir();
    let efi = root_dir
        .create_dir("EFI")
        .context("cannot create EFI directory on FAT image")?;
    let mut count = 0usize;
    copy_dir_to_fat(&root, &efi, &mut count)?;
    if !root.join("BOOT/BOOTx64.efi").is_file() && !root.join("OC/OpenCore.efi").is_file() {
        eprintln!("warning: EFI image has neither EFI/BOOT/BOOTx64.efi nor EFI/OC/OpenCore.efi");
    }
    drop(efi);
    drop(root_dir);
    fs.unmount().context("failed to flush FAT32 image")?;
    if count == 0 {
        bail!("no files were copied into the EFI image");
    }
    std::fs::rename(&pending.0, raw_out)?;
    Ok(count)
}

fn qemu_img() -> Result<PathBuf> {
    find_tool("qemu-img")
        .or_else(|| {
            let env = std::env::var_os("HAYATE_QEMU_IMG")?;
            let p = PathBuf::from(env);
            if p.is_file() { Some(p) } else { None }
        })
        .context("qemu-img is required to create disk images (install the qemu-img / qemu-utils package)")
}

/// Run `qemu-img convert -f raw -O qcow2 raw out`.
pub fn qemu_img_convert_raw_to_qcow2(raw: &Path, qcow2: &Path) -> Result<()> {
    let exe = qemu_img()?;
    let pending = PendingFile::new(qcow2)?;
    let out = Command::new(&exe)
        .env_remove("WSM_OSK")
        .args(["convert", "-m", "2", "-f", "raw", "-O", "qcow2"])
        .arg(raw)
        .arg(&pending.0)
        .output()
        .with_context(|| format!("failed to run {}", exe.display()))?;
    if !out.status.success() {
        bail!(
            "qemu-img convert failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    std::fs::rename(&pending.0, qcow2)
        .with_context(|| format!("cannot move {} into place", qcow2.display()))?;
    Ok(())
}

/// Build `out_qcow2` from an EFI directory (raw FAT32 → qcow2).
pub fn build_opencore_qcow2(efi_dir: &Path, out_qcow2: &Path) -> Result<()> {
    if let Some(parent) = out_qcow2.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let raw = PendingFile::new(out_qcow2)?;
    build_esp_raw(efi_dir, &raw.0)?;
    qemu_img_convert_raw_to_qcow2(&raw.0, out_qcow2)
}

/// Read back the file list from a FAT32 image (used by tests and diagnostics).
pub fn list_esp(image: &Path) -> Result<Vec<String>> {
    let file = File::open(image).with_context(|| format!("cannot open {}", image.display()))?;
    let fs = FileSystem::new(file, FsOptions::new()).context("not a readable FAT image")?;
    let mut out = Vec::new();
    fn walk(dir: &fatfs::Dir<'_, File>, prefix: &str, out: &mut Vec<String>) -> Result<()> {
        for entry in dir.iter() {
            let entry = entry?;
            let name = entry.file_name();
            let is_dir = entry.is_dir();
            if name == "." || name == ".." {
                continue;
            }
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            out.push(if is_dir {
                format!("{path}/")
            } else {
                path.clone()
            });
            if is_dir {
                let sub = dir.open_dir(&name)?;
                walk(&sub, &path, out)?;
            }
        }
        Ok(())
    }
    walk(&fs.root_dir(), "", &mut out)?;
    out.sort();
    let _ = fs.unmount();
    Ok(out)
}

#[allow(dead_code)]
fn _assert_read<T: Read>(_: T) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "hayate-efi-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn failed_efi_copy_preserves_existing_image() {
        let dir = tmp("esp-failed");
        let src = dir.join("source");
        std::fs::create_dir_all(src.join("OC")).unwrap();
        std::fs::write(src.join("OC/bad:name"), b"invalid").unwrap();
        let raw = dir.join("opencore.raw");
        std::fs::write(&raw, b"original").unwrap();
        assert!(build_esp_raw(&src, &raw).is_err());
        assert_eq!(std::fs::read(&raw).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn builds_fat32_image_with_efi_tree() {
        let dir = tmp("esp");
        let src = dir.join("release");
        std::fs::create_dir_all(src.join("EFI/BOOT")).unwrap();
        std::fs::create_dir_all(src.join("EFI/OC/Drivers")).unwrap();
        std::fs::write(src.join("EFI/BOOT/BOOTx64.efi"), b"boot-loader").unwrap();
        std::fs::write(src.join("EFI/OC/OpenCore.efi"), b"opencore").unwrap();
        std::fs::write(src.join("EFI/OC/Drivers/OpenRuntime.efi"), b"driver").unwrap();
        std::fs::write(src.join("EFI/OC/config.plist"), b"<plist/>").unwrap();
        let raw = dir.join("opencore.raw");
        let count = build_esp_raw(&src, &raw).unwrap();
        assert_eq!(count, 4);
        assert_eq!(std::fs::metadata(&raw).unwrap().len(), ESP_SIZE_BYTES);
        let files = list_esp(&raw).unwrap();
        assert!(files.contains(&"EFI/".to_string()), "{files:?}");
        assert!(
            files.contains(&"EFI/BOOT/BOOTx64.efi".to_string()),
            "{files:?}"
        );
        assert!(
            files.contains(&"EFI/OC/OpenCore.efi".to_string()),
            "{files:?}"
        );
        assert!(
            files.contains(&"EFI/OC/Drivers/OpenRuntime.efi".to_string()),
            "{files:?}"
        );
        // Read file content back.
        let file = File::open(&raw).unwrap();
        let fs = FileSystem::new(file, FsOptions::new()).unwrap();
        let mut f = fs.root_dir().open_file("EFI/OC/config.plist").unwrap();
        let mut text = String::new();
        f.read_to_string(&mut text).unwrap();
        assert_eq!(text, "<plist/>");
        drop(f);
        let _ = fs.unmount();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accepts_efi_folder_as_source() {
        let dir = tmp("efi");
        let src = dir.join("EFI");
        std::fs::create_dir_all(src.join("OC")).unwrap();
        std::fs::write(src.join("OC/OpenCore.efi"), b"x").unwrap();
        let raw = dir.join("x.raw");
        assert_eq!(build_esp_raw(&src, &raw).unwrap(), 1);
        let files = list_esp(&raw).unwrap();
        assert!(
            files.contains(&"EFI/OC/OpenCore.efi".to_string()),
            "{files:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_efi_directory() {
        let dir = tmp("bad");
        std::fs::write(dir.join("readme.txt"), b"x").unwrap();
        let err = build_esp_raw(&dir, &dir.join("out.raw"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("OpenCore EFI"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_resource_fork_junk() {
        let dir = tmp("junk");
        let src = dir.join("release");
        std::fs::create_dir_all(src.join("EFI/OC")).unwrap();
        std::fs::write(src.join("EFI/OC/OpenCore.efi"), b"x").unwrap();
        std::fs::write(src.join("EFI/OC/._OpenCore.efi"), b"junk").unwrap();
        std::fs::write(src.join("EFI/OC/.DS_Store"), b"junk").unwrap();
        let raw = dir.join("x.raw");
        assert_eq!(build_esp_raw(&src, &raw).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
