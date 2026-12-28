//! Hayate setup helpers: macOS recovery image acquisition (port of OpenCorePkg
//! macrecovery), OpenCore/OVMF asset handling, EFI image building and small
//! process helpers shared by the CLI.

pub mod apple_key;
pub mod assets;
pub mod efi;
pub mod http;
pub mod macrecovery;

pub use assets::{
    ensure_vars_copy, fetch_opencore, fetch_ovmf, find_dmg2img, find_ovmf, find_qemu,
    find_qemu_img, opencore_asset_path, ovmf_candidates, recovery_dir, OpenCoreSource, OvmfPaths,
    OSX_KVM_COMMIT,
};
pub use http::{find_tool, CurlHttp, Http, HttpResult};
pub use macrecovery::{
    download_recovery, find_product, get_image_info, get_session, parse_chunklist, save_image,
    verify_chunklist_bytes, verify_image, verify_signature, ChunkInfo, ChunkList, ImageInfo,
    Product, RecoveryDownload, PRODUCTS,
};

/// Convert a downloaded RecoveryImage.dmg into a raw `BaseSystem.img` using
/// `dmg2img`. Returns the output path.
pub fn convert_dmg_to_img(dmg: &std::path::Path, out_img: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::{bail, Context};
    let exe = find_dmg2img()
        .context("dmg2img is required to convert the recovery DMG (install the dmg2img package)")?;
    if let Some(parent) = out_img.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pending = http::PendingFile::new(out_img)?;
    let tmp = &pending.0;
    let output = std::process::Command::new(&exe)
        .env_remove("WSM_OSK")
        .arg("-s")
        .arg(dmg)
        .arg(tmp)
        .output()
        .with_context(|| format!("failed to run {}", exe.display()))?;
    if !output.status.success() {
        bail!(
            "dmg2img failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    if tmp.metadata()?.len() == 0 {
        bail!("dmg2img produced an empty image");
    }
    std::fs::rename(tmp, out_img).with_context(|| format!("cannot store {}", out_img.display()))?;
    Ok(())
}
