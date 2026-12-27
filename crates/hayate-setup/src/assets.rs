//! Asset management: OpenCore boot image, OVMF firmware and their discovery.
//! OpenCore.qcow2 and the OVMF blobs are fetched at runtime from the pinned
//! OSX-KVM commit (they are not bundled with Hayate).

use crate::efi;
use crate::http::{find_tool, CurlHttp, Http};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Pinned kholia/OSX-KVM commit used as the source of OpenCore/OVMF assets.
pub const OSX_KVM_COMMIT: &str = "4c378a4b5e0b219783683012bec680325eb40719";
pub const OSX_KVM_RAW: &str = "https://raw.githubusercontent.com/kholia/OSX-KVM";

pub fn opencore_url() -> String {
    format!("{OSX_KVM_RAW}/{OSX_KVM_COMMIT}/OpenCore/OpenCore.qcow2")
}
pub fn ovmf_code_url() -> String {
    format!("{OSX_KVM_RAW}/{OSX_KVM_COMMIT}/OVMF_CODE_4M.fd")
}
pub fn ovmf_vars_url() -> String {
    format!("{OSX_KVM_RAW}/{OSX_KVM_COMMIT}/OVMF_VARS-1920x1080.fd")
}

/// Known size of OSX-KVM OpenCore.qcow2 (sanity check against truncated files).
pub const OPENCORE_MIN_BYTES: u64 = 1_000_000;
pub const OVMF_CODE_MIN_BYTES: u64 = 1_000_000;
pub const OVMF_VARS_MIN_BYTES: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvmfPaths {
    pub code: PathBuf,
    pub vars: PathBuf,
}

pub fn opencore_dir(assets_dir: &Path) -> PathBuf {
    assets_dir.join("opencore")
}
pub fn opencore_asset_path(assets_dir: &Path) -> PathBuf {
    opencore_dir(assets_dir).join("OpenCore.qcow2")
}
pub fn ovmf_dir(assets_dir: &Path) -> PathBuf {
    assets_dir.join("ovmf")
}
pub fn recovery_dir(assets_dir: &Path) -> PathBuf {
    assets_dir.join("recovery")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenCoreSource {
    /// Download from the pinned OSX-KVM commit.
    Download,
    /// Download from an explicit https/http URL.
    Url(String),
    /// Copy a local OpenCore.qcow2 file.
    File(PathBuf),
    /// Build the image from an extracted EFI directory (needs qemu-img).
    EfiDir(PathBuf),
}

/// List of (code, vars) firmware pairs to probe, in priority order.
pub fn ovmf_candidates(assets_dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let ov = ovmf_dir(assets_dir);
    let mut list = vec![
        (
            ov.join("OVMF_CODE_4M.fd"),
            ov.join("OVMF_VARS-1920x1080.fd"),
        ),
        (ov.join("OVMF_CODE_4M.fd"), ov.join("OVMF_VARS_4M.fd")),
        // Arch Linux edk2-ovmf
        (
            PathBuf::from("/usr/share/edk2/x64/OVMF_CODE.4m.fd"),
            PathBuf::from("/usr/share/edk2/x64/OVMF_VARS.4m.fd"),
        ),
        // Fedora / RHEL edk2-ovmf
        (
            PathBuf::from("/usr/share/edk2-ovmf/x64/OVMF_CODE.4m.fd"),
            PathBuf::from("/usr/share/edk2-ovmf/x64/OVMF_VARS.4m.fd"),
        ),
        // Debian / Ubuntu OVMF
        (
            PathBuf::from("/usr/share/OVMF/OVMF_CODE_4M.fd"),
            PathBuf::from("/usr/share/OVMF/OVMF_VARS_4M.fd"),
        ),
        (
            PathBuf::from("/usr/share/ovmf/OVMF_CODE_4M.fd"),
            PathBuf::from("/usr/share/ovmf/OVMF_VARS_4M.fd"),
        ),
        (
            PathBuf::from("/usr/share/edk2/ovmf/OVMF_CODE_4M.fd"),
            PathBuf::from("/usr/share/edk2/ovmf/OVMF_VARS_4M.fd"),
        ),
    ];
    list.retain(|(code, vars)| {
        asset_size(code) >= OVMF_CODE_MIN_BYTES && asset_size(vars) >= OVMF_VARS_MIN_BYTES
    });
    list
}

/// First usable (code, vars) pair: Hayate assets first, then system firmware.
pub fn find_ovmf(assets_dir: &Path) -> Option<OvmfPaths> {
    ovmf_candidates(assets_dir)
        .into_iter()
        .next()
        .map(|(code, vars)| OvmfPaths { code, vars })
}

const CODE_SHA: &str = "7decd7fa9965e7f943a1f79d1d05ce6d881540d625cc2a9641a57f89721b4577";
const VARS_SHA: &str = "6ed987af3a3c155be71665f510eae3e007eda9b8b94afd59d45e91c4a11565cc";
const OPENCORE_SHA: &str = "6ed36c0c2a4206ccc695f6b1a734a1cc6f94d288b0517c705d351c63cb92a6f3";

fn verify_asset(path: &Path, expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut hash)?;
    if format!("{:x}", hash.finalize()) != expected {
        bail!("SHA-256 mismatch for pinned firmware; existing file preserved");
    }
    Ok(())
}

fn download_firmware(url: String, dest: &Path, expected: &str) -> Result<crate::http::PendingFile> {
    let pending = crate::http::PendingFile::new(dest)?;
    CurlHttp.download(&url, &[], &pending.0)?;
    verify_asset(&pending.0, expected)?;
    Ok(pending)
}

pub fn fetch_ovmf(assets_dir: &Path) -> Result<OvmfPaths> {
    let dir = ovmf_dir(assets_dir);
    std::fs::create_dir_all(&dir)?;
    let code = dir.join("OVMF_CODE_4M.fd");
    let vars = dir.join("OVMF_VARS-1920x1080.fd");
    std::thread::scope(|scope| -> Result<()> {
        let worker = scope.spawn(|| download_firmware(ovmf_code_url(), &code, CODE_SHA));
        let result = download_firmware(ovmf_vars_url(), &vars, VARS_SHA);
        let new_code = worker
            .join()
            .map_err(|_| anyhow::anyhow!("OVMF worker stopped"))?
            .context("OVMF code download failed")?;
        let new_vars = result.context("OVMF variables download failed")?;
        std::fs::rename(&new_code.0, &code)?;
        std::fs::rename(&new_vars.0, &vars)?;
        Ok(())
    })?;
    Ok(OvmfPaths { code, vars })
}

pub fn asset_size(p: &Path) -> u64 {
    std::fs::metadata(p)
        .ok()
        .filter(|meta| meta.is_file())
        .map_or(0, |meta| meta.len())
}

/// Copy the OVMF variable store into the VM directory so each VM gets its own
/// writable NVRAM. Returns the per-VM vars path.
pub fn ensure_vars_copy(seed_vars: &Path, vm_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(vm_dir)
        .with_context(|| format!("cannot create {}", vm_dir.display()))?;
    let dest = vm_dir.join("OVMF_VARS.fd");
    match std::fs::symlink_metadata(&dest) {
        Ok(meta) if meta.is_file() && meta.len() >= OVMF_VARS_MIN_BYTES => return Ok(dest),
        Ok(_) => bail!(
            "invalid VM NVRAM at {}; back it up and restore a valid regular file before starting",
            dest.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let pending = crate::http::PendingFile::new(&dest)?;
    let mut seed = std::fs::File::open(seed_vars)?;
    let mut copy = std::fs::File::options().write(true).open(&pending.0)?;
    if std::io::copy(&mut seed, &mut copy)? < OVMF_VARS_MIN_BYTES {
        bail!("OVMF vars template is too small: {}", seed_vars.display());
    }
    copy.sync_all()?;
    std::fs::hard_link(&pending.0, &dest)
        .with_context(|| format!("cannot create {}", dest.display()))?;
    Ok(dest)
}

/// Prepare `<assets>/opencore/OpenCore.qcow2` from the requested source.
pub fn fetch_opencore(assets_dir: &Path, source: &OpenCoreSource) -> Result<PathBuf> {
    let dir = opencore_dir(assets_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let final_path = opencore_asset_path(assets_dir);
    let pending = crate::http::PendingFile::new(&final_path)?;
    let dest = &pending.0;
    match source {
        OpenCoreSource::Download => {
            let http = CurlHttp;
            http.download(&opencore_url(), &[], dest)
                .context("failed to download OpenCore.qcow2 from the pinned OSX-KVM commit")?;
            verify_asset(dest, OPENCORE_SHA)?;
        }
        OpenCoreSource::Url(url) => {
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                bail!("OpenCore URL must use http or https");
            }
            let http = CurlHttp;
            http.download(url, &[], dest)
                .context("failed to download custom OpenCore.qcow2")?;
        }
        OpenCoreSource::File(src) => {
            if !src.is_file() {
                bail!("OpenCore file not found: {}", src.display());
            }
            std::fs::copy(src, dest).with_context(|| format!("cannot copy {}", src.display()))?;
        }
        OpenCoreSource::EfiDir(src) => {
            if !src.is_dir() {
                bail!("EFI directory not found: {}", src.display());
            }
            efi::build_opencore_qcow2(src, dest)?;
        }
    }
    let n = asset_size(dest);
    if n < OPENCORE_MIN_BYTES {
        bail!("OpenCore.qcow2 is suspiciously small ({n} bytes); refusing to keep it");
    }
    std::fs::rename(dest, &final_path)?;
    Ok(final_path)
}

/// Locate `qemu-system-x86_64`, honoring `$HAYATE_QEMU_BIN` then `$PATH`.
pub fn find_qemu() -> Option<PathBuf> {
    find_tool("qemu-system-x86_64")
}

pub fn find_qemu_img() -> Option<PathBuf> {
    find_tool("qemu-img")
}

pub fn find_dmg2img() -> Option<PathBuf> {
    find_tool("dmg2img")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_corruption_and_preserves_installed_image() {
        let dir = std::env::temp_dir().join(format!("wsm-oc-{}", rand::random::<u64>()));
        std::fs::create_dir_all(opencore_dir(&dir)).unwrap();
        let installed = opencore_asset_path(&dir);
        std::fs::write(&installed, b"abc").unwrap();
        verify_asset(
            &installed,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        .unwrap();
        assert!(verify_asset(&installed, OPENCORE_SHA).is_err());
        let small = dir.join("small");
        std::fs::write(&small, b"bad").unwrap();
        assert!(fetch_opencore(&dir, &OpenCoreSource::File(small)).is_err());
        assert_eq!(std::fs::read(installed).unwrap(), b"abc");
        assert_eq!(std::fs::read_dir(opencore_dir(&dir)).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn urls_are_pinned() {
        assert!(opencore_url().contains(OSX_KVM_COMMIT));
        assert!(opencore_url().ends_with("/OpenCore/OpenCore.qcow2"));
        assert!(ovmf_code_url().ends_with("/OVMF_CODE_4M.fd"));
        assert!(ovmf_vars_url().ends_with("/OVMF_VARS-1920x1080.fd"));
    }

    #[test]
    fn candidates_only_include_existing_files() {
        let dir = std::env::temp_dir().join(format!("hayate-assets-{}", std::process::id()));
        std::fs::create_dir_all(ovmf_dir(&dir)).unwrap();
        let code = ovmf_dir(&dir).join("OVMF_CODE_4M.fd");
        let vars = ovmf_dir(&dir).join("OVMF_VARS-1920x1080.fd");
        std::fs::write(&code, vec![0u8; OVMF_CODE_MIN_BYTES as usize]).unwrap();
        std::fs::write(&vars, [0; 16]).unwrap();
        assert!(!ovmf_candidates(&dir).iter().any(|pair| pair.0 == code));
        std::fs::write(&vars, vec![0u8; OVMF_VARS_MIN_BYTES as usize]).unwrap();
        let found = find_ovmf(&dir).expect("asset ovmf should be found first");
        assert_eq!(found.code, ovmf_dir(&dir).join("OVMF_CODE_4M.fd"));
        assert_eq!(found.vars, ovmf_dir(&dir).join("OVMF_VARS-1920x1080.fd"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_opencore_from_file_and_validate_size() {
        let dir = std::env::temp_dir().join(format!("hayate-oc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.qcow2");
        // Too small: must be rejected.
        std::fs::write(&src, vec![0u8; 2048]).unwrap();
        let err = fetch_opencore(&dir, &OpenCoreSource::File(src.clone()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("suspiciously small"), "{err}");
        assert!(!opencore_asset_path(&dir).exists());
        // Large enough: accepted.
        std::fs::write(&src, vec![7u8; (OPENCORE_MIN_BYTES + 10) as usize]).unwrap();
        let dest = fetch_opencore(&dir, &OpenCoreSource::File(src)).unwrap();
        assert_eq!(dest, opencore_asset_path(&dir));
        assert_eq!(asset_size(&dest), OPENCORE_MIN_BYTES + 10);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_urls_and_missing_efi() {
        let dir = std::env::temp_dir().join(format!("hayate-oc2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(fetch_opencore(&dir, &OpenCoreSource::Url("file:///etc/passwd".into())).is_err());
        assert!(fetch_opencore(&dir, &OpenCoreSource::EfiDir(dir.join("nope"))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vars_copy_is_per_vm_and_preserved() {
        let dir = std::env::temp_dir().join(format!("hayate-vars-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let seed = dir.join("seed.fd");
        let vmdir = dir.join("vm");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&seed, b"truncated").unwrap();
        assert!(ensure_vars_copy(&seed, &vmdir).is_err());
        assert_eq!(std::fs::read_dir(&vmdir).unwrap().count(), 0);
        std::fs::write(&seed, vec![1u8; OVMF_VARS_MIN_BYTES as usize + 1]).unwrap();
        let dest = ensure_vars_copy(&seed, &vmdir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(dest.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(dest.starts_with(&vmdir));
        assert_eq!(asset_size(&dest), OVMF_VARS_MIN_BYTES + 1);
        // Existing per-VM vars must not be overwritten (NVRAM persists).
        std::fs::write(&dest, vec![2u8; OVMF_VARS_MIN_BYTES as usize + 1]).unwrap();
        ensure_vars_copy(&seed, &vmdir).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap()[0], 2);
        std::fs::write(&dest, b"keep").unwrap();
        assert!(ensure_vars_copy(&seed, &vmdir).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"keep");
        std::fs::remove_file(&dest).unwrap();
        std::os::unix::fs::symlink(&seed, &dest).unwrap();
        assert!(ensure_vars_copy(&seed, &vmdir).is_err());
        assert!(dest.is_symlink());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
