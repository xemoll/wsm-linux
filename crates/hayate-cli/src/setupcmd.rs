//! `wsm-linux setup ...`: recovery media, OpenCore image and OVMF firmware.

use anyhow::{bail, Context, Result};
use hayate_proto::paths;
use hayate_setup::{CurlHttp, OpenCoreSource, OvmfPaths, PRODUCTS};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

use super::{util, Ctx, SetupCmd};

fn human(n: u64) -> String {
    util::human_bytes(n)
}

fn report_json(ctx: &Ctx, v: serde_json::Value) -> Result<()> {
    if ctx.json {
        util::print_json(&v)?;
    }
    Ok(())
}

/// Find a cached (chunklist, dmg) pair in `dir`, deterministic order.
fn cached_recovery(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut chunklists = Vec::new();
    let mut dmgs = Vec::new();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        match p.extension().and_then(|e| e.to_str()) {
            Some("chunklist") => chunklists.push(p),
            Some("dmg") => dmgs.push(p),
            _ => {}
        }
    }
    chunklists.sort();
    dmgs.sort();
    if chunklists.len() == 1 && dmgs.len() == 1 {
        Some((chunklists.remove(0), dmgs.remove(0)))
    } else {
        None
    }
}

fn image_stamp(path: &Path, product: &str) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let info = fs::metadata(path)?;
    if !info.is_file() || info.len() == 0 {
        bail!("empty or invalid image: {}", path.display());
    }
    Ok(format!(
        "{product}:{}:{}:{}:{}",
        info.ino(),
        info.len(),
        info.mtime(),
        info.mtime_nsec()
    ))
}

fn stamp_image(path: &Path, product: &str) -> Result<()> {
    super::vm::write_atomic(
        &path.with_added_extension("product"),
        &image_stamp(path, product)?,
    )
}

fn matches_product(path: &Path, product: &str) -> bool {
    let Ok(stamp) = image_stamp(path, product) else {
        return false;
    };
    fs::read_to_string(path.with_added_extension("product")).is_ok_and(|stored| stored == stamp)
}

fn try_reuse(dir: &Path, product: &str) -> Option<(PathBuf, PathBuf, usize, u64)> {
    let (cl_path, dmg) = cached_recovery(dir)?;
    if !matches_product(&dmg, product) {
        return None;
    }
    let data = fs::read(&cl_path).ok()?;
    let cl = hayate_setup::verify_chunklist_bytes(&data).ok()?;
    let mut cb = |_done: usize, _total: usize| {};
    let bytes = hayate_setup::verify_image(&dmg, &cl, &mut cb).ok()?;
    Some((cl_path, dmg, cl.chunks.len(), bytes))
}

fn cmd_recovery(
    ctx: &Ctx,
    product: &str,
    out: &Option<PathBuf>,
    no_convert: bool,
    force: bool,
) -> Result<i32> {
    let Some(prod) = hayate_setup::find_product(product) else {
        let names: Vec<&str> = PRODUCTS.iter().map(|p| p.short).collect();
        bail!(
            "unknown macOS product '{product}'; available: {}",
            names.join(", ")
        );
    };
    let assets = paths::assets_dir();
    let dest = out
        .clone()
        .unwrap_or_else(|| hayate_setup::recovery_dir(&assets));
    fs::create_dir_all(&dest).with_context(|| format!("cannot create {}", dest.display()))?;
    let directory = fs::File::open(&dest)?;
    directory
        .try_lock()
        .context("recovery directory is in use; let the other setup finish")?;
    let base = dest.join("BaseSystem.img");

    if !force && !no_convert && matches_product(&base, prod.short) {
        let size = fs::metadata(&base).map(|m| m.len()).unwrap_or(0);
        if !ctx.json {
            println!(
                "wsm-linux setup: BaseSystem.img already present at {} ({}) — use --force to download again",
                base.display(),
                human(size)
            );
        }
        report_json(
            ctx,
            json!({
                "product": prod.short,
                "name": prod.name,
                "base_system": base,
                "bytes": size,
                "converted": true,
                "reused": true,
            }),
        )?;
        return Ok(0);
    }

    let cached = if force {
        None
    } else {
        try_reuse(&dest, prod.short)
    };
    let reused = cached.is_some();
    let (chunklist_path, dmg_path, chunks, bytes) = if let Some(pair) = cached {
        pair
    } else {
        let r = hayate_setup::download_recovery(&CurlHttp, prod, &dest, &mut |m| {
            eprintln!("  {m}");
        })?;
        stamp_image(&r.dmg_path, prod.short)?;
        (r.chunklist_path, r.dmg_path, r.chunks, r.bytes)
    };

    if !ctx.json {
        println!(
            "recovery image {} — {} verified chunks, {} ({})",
            prod.name,
            chunks,
            dmg_path.display(),
            human(bytes)
        );
        if reused {
            println!("  reused cached image");
        }
    }

    let converted = if no_convert {
        if !ctx.json {
            println!(
                "  skipped conversion (--no-convert); convert later with: dmg2img -s {} {}",
                dmg_path.display(),
                base.display()
            );
        }
        false
    } else {
        if !ctx.json {
            eprintln!(
                "  converting {} -> {} with dmg2img...",
                dmg_path.display(),
                base.display()
            );
        }
        hayate_setup::convert_dmg_to_img(&dmg_path, &base)?;
        stamp_image(&base, prod.short)?;
        let sz = fs::metadata(&base).map(|m| m.len()).unwrap_or(0);
        if !ctx.json {
            println!("  BaseSystem.img ready: {} ({})", base.display(), human(sz));
            println!("  install macOS with: wsm-linux up <vm> --install");
        }
        true
    };

    report_json(
        ctx,
        json!({
            "product": prod.short,
            "name": prod.name,
            "dmg": dmg_path,
            "chunklist": chunklist_path,
            "chunks": chunks,
            "bytes": bytes,
            "base_system": if converted { Some(base) } else { None },
            "converted": converted,
            "reused": reused,
        }),
    )?;
    Ok(0)
}

fn ovmf_json(o: &OvmfPaths) -> serde_json::Value {
    json!({ "code": o.code, "vars": o.vars })
}

fn cmd_opencore(
    ctx: &Ctx,
    from_file: &Option<PathBuf>,
    from_efi: &Option<PathBuf>,
    from_url: &Option<String>,
    skip_ovmf: bool,
    force: bool,
) -> Result<i32> {
    let assets = paths::assets_dir();
    let dest = hayate_setup::opencore_asset_path(&assets);
    let explicit = from_file.is_some() || from_efi.is_some() || from_url.is_some();
    let source = if let Some(f) = from_file {
        OpenCoreSource::File(f.clone())
    } else if let Some(d) = from_efi {
        OpenCoreSource::EfiDir(d.clone())
    } else if let Some(u) = from_url {
        OpenCoreSource::Url(u.clone())
    } else {
        OpenCoreSource::Download
    };
    let reused = !force
        && !explicit
        && hayate_setup::assets::asset_size(&dest) >= hayate_setup::assets::OPENCORE_MIN_BYTES;
    let opencore = if reused {
        dest.clone()
    } else {
        if !ctx.json {
            eprintln!("  fetching OpenCore boot image into {}...", dest.display());
        }
        hayate_setup::fetch_opencore(&assets, &source)?
    };
    let oc_size = fs::metadata(&opencore).map(|m| m.len()).unwrap_or(0);
    if !ctx.json {
        println!(
            "OpenCore: {} ({}){}",
            opencore.display(),
            human(oc_size),
            if reused { " — reused" } else { "" }
        );
    }

    let ovmf: Option<OvmfPaths> = if skip_ovmf {
        None
    } else if let Some(o) = hayate_setup::find_ovmf(&assets) {
        if !ctx.json {
            println!("OVMF: {} / {}", o.code.display(), o.vars.display());
        }
        Some(o)
    } else {
        if !ctx.json {
            eprintln!("  OVMF firmware not found; downloading pinned OVMF from OSX-KVM...");
        }
        let o = hayate_setup::fetch_ovmf(&assets)?;
        if !ctx.json {
            println!("OVMF: {} / {}", o.code.display(), o.vars.display());
        }
        Some(o)
    };

    if !ctx.json {
        println!("next steps:");
        println!("  wsm-linux setup recovery --product sonoma");
        println!("  wsm-linux disk create macos --size 64G");
        println!("  wsm-linux up macos --install");
    }
    report_json(
        ctx,
        json!({
            "opencore": opencore,
            "bytes": oc_size,
            "reused": reused,
            "ovmf": ovmf.as_ref().map(ovmf_json),
        }),
    )?;
    Ok(0)
}

fn cmd_ovmf(ctx: &Ctx, force: bool) -> Result<i32> {
    let assets = paths::assets_dir();
    let (o, reused) = if !force {
        match hayate_setup::find_ovmf(&assets) {
            Some(o) => (o, true),
            None => (hayate_setup::fetch_ovmf(&assets)?, false),
        }
    } else {
        (hayate_setup::fetch_ovmf(&assets)?, false)
    };
    if !ctx.json {
        println!(
            "OVMF: {} / {}{}",
            o.code.display(),
            o.vars.display(),
            if reused {
                " — already available"
            } else {
                " — downloaded"
            }
        );
    }
    report_json(
        ctx,
        json!({ "code": o.code, "vars": o.vars, "reused": reused }),
    )?;
    Ok(0)
}

pub fn run(ctx: &Ctx, cmd: &SetupCmd) -> Result<i32> {
    match cmd {
        SetupCmd::Verify { dir } => {
            let dir = dir
                .clone()
                .unwrap_or_else(|| hayate_setup::recovery_dir(&paths::assets_dir()));
            let (manifest, image) = cached_recovery(&dir).with_context(|| {
                format!(
                    "expected exactly one .chunklist and one .dmg in {}",
                    dir.display()
                )
            })?;
            let signed = hayate_setup::verify_chunklist_bytes(&fs::read(&manifest)?)?;
            let bytes = hayate_setup::verify_image(&image, &signed, &mut |_, _| {})?;
            if ctx.json {
                util::print_json(
                    &json!({"verified": true, "bytes": bytes, "chunks": signed.chunks.len(), "image": image}),
                )?;
            } else {
                println!(
                    "Verified {}: {} chunks, {}",
                    image.display(),
                    signed.chunks.len(),
                    human(bytes)
                );
            }
            Ok(0)
        }
        SetupCmd::Recovery {
            product,
            out,
            no_convert,
            force,
        } => cmd_recovery(ctx, product, out, *no_convert, *force),
        SetupCmd::Opencore {
            from_file,
            from_efi,
            from_url,
            skip_ovmf,
            force,
        } => cmd_opencore(ctx, from_file, from_efi, from_url, *skip_ovmf, *force),
        SetupCmd::Ovmf { force } => cmd_ovmf(ctx, *force),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_requires_same_product_and_unchanged_image() {
        let dir = std::env::temp_dir().join(format!("wsm-product-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("BaseSystem.img");
        fs::write(&path, b"image").unwrap();
        assert!(!matches_product(&path, "sonoma"));
        stamp_image(&path, "sonoma").unwrap();
        assert!(matches_product(&path, "sonoma"));
        assert!(!matches_product(&path, "ventura"));
        fs::write(&path, b"cut").unwrap();
        assert!(!matches_product(&path, "sonoma"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cached_pair_requires_one_of_each() {
        let dir = std::env::temp_dir().join(format!(
            "hayate-cli-cache-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("A.chunklist"), b"x").unwrap();
        assert!(cached_recovery(&dir).is_none());
        fs::write(dir.join("A.dmg"), b"y").unwrap();
        let pair = cached_recovery(&dir).unwrap();
        assert_eq!(pair.0.file_name().unwrap(), "A.chunklist");
        assert_eq!(pair.1.file_name().unwrap(), "A.dmg");
        fs::write(dir.join("B.dmg"), b"z").unwrap();
        assert!(cached_recovery(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
