//! Transferred macOS app/package manifest, SHA-256 verification, and helper
//! commands (`wsm-linux transfer info`, `wsm-linux transfer verify`, `wsm-linux transfer cleanup`).

use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use hayate_proto::config::Config;
use hayate_proto::paths;
use hayate_share::protocol::{
    cleanup_stale_temp_files, format_bytes, is_temp_upload_name, macos_pull_command,
    macos_push_command, scan_transfer_dir, sha256_file, summarize_transfer_dir,
};
#[cfg(test)]
use hayate_share::protocol::{is_macos_software_artifact, TransferEntry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{desktop, sshcmd, util, Ctx, TransferCmd};

/// Persistent SHA-256 manifest stored beside transferred apps (`manifest.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferManifest {
    pub version: u32,
    pub items: Vec<ManifestItem>,
}

/// One checksummed entry in `TransferManifest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestItem {
    pub name: String,
    pub size: u64,
    pub category: String,
    pub sha256: String,
    pub modified_unix: u64,
}

impl TransferManifest {
    pub fn build_for_dir(root: &Path) -> Result<Self> {
        let entries = scan_transfer_dir(root)
            .with_context(|| format!("cannot scan transfer dir {}", root.display()))?;
        let mut items = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.name == "manifest.json" {
                continue;
            }
            let sha256 = sha256_file(&entry.path)
                .with_context(|| format!("cannot hash {}", entry.path.display()))?;
            items.push(ManifestItem {
                name: entry.name,
                size: entry.size,
                category: entry.category.as_str().to_string(),
                sha256,
                modified_unix: entry.modified_unix,
            });
        }
        Ok(Self { version: 1, items })
    }

    pub fn write_to(&self, path: &Path) -> Result<()> {
        let body = serde_json::to_string_pretty(self).context("cannot serialize manifest")?;
        util::publish_file(path, true, |tmp| Ok(fs::write(tmp, body)?))
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("cannot read manifest {}", path.display()))?;
        let m: Self = serde_json::from_str(&text)
            .with_context(|| format!("invalid manifest JSON {}", path.display()))?;
        Ok(m)
    }

    /// Verify every listed file against its recorded size and SHA-256 digest.
    pub fn verify_dir(&self, root: &Path) -> VerifyReport {
        let mut report = VerifyReport::default();
        for item in &self.items {
            let path = root.join(&item.name);
            if path.parent() != Some(root)
                || path.file_name().and_then(|name| name.to_str()) != Some(&item.name)
            {
                report.mismatched.push(VerifyMismatch {
                    name: item.name.clone(),
                    reason: "invalid filename".into(),
                });
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                report.missing.push(item.name.clone());
                continue;
            };
            if !meta.is_file() {
                report.missing.push(item.name.clone());
                continue;
            }
            if meta.len() != item.size {
                report.mismatched.push(VerifyMismatch {
                    name: item.name.clone(),
                    reason: format!("size mismatch (expected {}, got {})", item.size, meta.len()),
                });
                continue;
            }
            match sha256_file(&path) {
                Ok(actual) if actual == item.sha256 => {
                    report.verified.push(item.name.clone());
                }
                Ok(actual) => {
                    report.mismatched.push(VerifyMismatch {
                        name: item.name.clone(),
                        reason: format!(
                            "sha256 mismatch (expected {}, got {actual})",
                            item.sha256.chars().take(12).collect::<String>()
                        ),
                    });
                }
                Err(e) => {
                    report.mismatched.push(VerifyMismatch {
                        name: item.name.clone(),
                        reason: format!("read error: {e}"),
                    });
                }
            }
        }
        report
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyMismatch {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyReport {
    pub verified: Vec<String>,
    pub missing: Vec<String>,
    pub mismatched: Vec<VerifyMismatch>,
}

impl VerifyReport {
    pub fn is_ok(&self) -> bool {
        self.missing.is_empty() && self.mismatched.is_empty()
    }
}

/// Filter entries to macOS software artifacts (`.app.zip`, `.dmg`, `.pkg`).
#[cfg(test)]
pub fn software_entries(entries: &[TransferEntry]) -> Vec<&TransferEntry> {
    entries
        .iter()
        .filter(|e| is_macos_software_artifact(&e.name))
        .collect()
}

/// Return the default `manifest.json` path inside a transfer directory.
pub fn manifest_path(root: &Path) -> PathBuf {
    root.join("manifest.json")
}

/// CLI handler for `wsm-linux transfer info [--dir DIR] [--port PORT]`.
pub fn cmd_info(ctx: &Ctx, root: &Path, port: u16) -> Result<i32> {
    let stats = summarize_transfer_dir(root, Duration::from_secs(300))
        .with_context(|| format!("cannot inspect {}", root.display()))?;
    let sample_push = macos_push_command("AppName", "10.0.2.2", port);
    let sample_pull = macos_pull_command("AppName.app.zip", "10.0.2.2", port);

    if ctx.json {
        util::print_json(&json!({
            "dir": root,
            "port": port,
            "guest_url": format!("http://10.0.2.2:{port}/"),
            "host_url": format!("http://127.0.0.1:{port}/"),
            "stats": {
                "file_count": stats.file_count,
                "total_bytes": stats.total_bytes,
                "app_archives": stats.app_archives,
                "disk_images": stats.disk_images,
                "installers": stats.installers,
                "stale_temp_files": stats.stale_temp_files,
            },
            "commands": {
                "push_from_macos": sample_push,
                "pull_to_macos": sample_pull,
            },
        }))?;
    } else {
        println!("wsm-linux transfer info  dir={}", root.display());
        println!("  host url      http://127.0.0.1:{port}/");
        println!("  guest url     http://10.0.2.2:{port}/");
        println!(
            "  files         {} total ({}, apps={}, dmg={}, pkg={}, stale_tmp={})",
            stats.file_count,
            format_bytes(stats.total_bytes),
            stats.app_archives,
            stats.disk_images,
            stats.installers,
            stats.stale_temp_files
        );
        println!("\npush installed .app from macOS Terminal:");
        println!("  {sample_push}");
        println!("\npull .app.zip into macOS /Applications:");
        println!("  {sample_pull}");
    }
    Ok(0)
}

/// CLI handler for `wsm-linux transfer verify [--dir DIR] [--write]`.
pub fn cmd_verify(ctx: &Ctx, root: &Path, write_manifest: bool) -> Result<i32> {
    let mp = manifest_path(root);
    if write_manifest {
        fs::create_dir_all(root).with_context(|| format!("cannot create {}", root.display()))?;
        let manifest = TransferManifest::build_for_dir(root)?;
        manifest.write_to(&mp)?;
        if ctx.json {
            util::print_json(&json!({
                "action": "write",
                "manifest": mp,
                "items": manifest.items.len(),
            }))?;
        } else {
            println!(
                "wrote manifest {} ({} item(s))",
                mp.display(),
                manifest.items.len()
            );
        }
        return Ok(0);
    }

    let manifest = TransferManifest::load_from(&mp)?;
    let report = manifest.verify_dir(root);
    if ctx.json {
        let mis: Vec<Value> = report
            .mismatched
            .iter()
            .map(|m| json!({ "name": m.name, "reason": m.reason }))
            .collect();
        util::print_json(&json!({
            "ok": report.is_ok(),
            "verified": report.verified,
            "missing": report.missing,
            "mismatched": mis,
        }))?;
    } else {
        println!(
            "wsm-linux transfer verify  ok={}  verified={}  missing={}  mismatched={}",
            report.is_ok(),
            report.verified.len(),
            report.missing.len(),
            report.mismatched.len()
        );
        for m in &report.missing {
            println!("  [MISS] {m}");
        }
        for mm in &report.mismatched {
            println!("  [FAIL] {}: {}", mm.name, mm.reason);
        }
    }
    Ok(if report.is_ok() { 0 } else { 1 })
}

/// CLI handler for `wsm-linux transfer cleanup [--dir DIR] [--max-age-s SECS]`.
pub fn cmd_cleanup(ctx: &Ctx, root: &Path, max_age_s: u64) -> Result<i32> {
    let removed = cleanup_stale_temp_files(root, Duration::from_secs(max_age_s))
        .with_context(|| format!("cannot clean {}", root.display()))?;
    if ctx.json {
        util::print_json(&json!({
            "dir": root,
            "removed": removed,
            "max_age_s": max_age_s,
        }))?;
    } else {
        println!(
            "removed {removed} stale temp upload file(s) from {}",
            root.display()
        );
    }
    Ok(0)
}

/// Validate and strip a trailing `.app` suffix from a macOS application name.
pub fn validate_app_name(app: &str) -> Result<&str> {
    let app = app.trim();
    let clean = app.strip_suffix(".app").unwrap_or(app).trim();
    if clean.is_empty()
        || clean == "."
        || clean == ".."
        || clean.contains('/')
        || clean.contains('\\')
        || clean.chars().any(char::is_control)
    {
        bail!("invalid app name: '{app}'");
    }
    Ok(clean)
}

/// Canonical archive filename stored in the host transfer directory.
pub fn archive_filename(clean_app: &str) -> String {
    format!("{clean_app}.app.zip")
}

fn push_file(ctx: &Ctx, cfg: &Config, name: &str, path: &Path, open: bool) -> Result<i32> {
    let filename = path
        .file_name()
        .and_then(|part| part.to_str())
        .context("expected a UTF-8 filename")?;
    if filename.chars().any(char::is_control) {
        bail!("filename contains control characters");
    }
    let lower = filename.to_ascii_lowercase();
    if open
        && ![".dmg", ".pkg", ".app.zip"]
            .iter()
            .any(|ext| lower.ends_with(ext))
    {
        bail!("--open requires a .dmg, .pkg or .app.zip file");
    }
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("expected a regular file, not a directory or device");
    }
    let bytes = metadata.len();
    let dest = util::shell_quote(&format!("./{filename}"));
    let launch = if open {
        r#"open "$dest" || { echo 'file copied but macOS could not open it' >&2; exit 1; }"#
    } else {
        ""
    };
    let remote = format!(
        r#"set -eu
umask 077
mkdir -p "$HOME/Downloads"
cd "$HOME/Downloads"
dest={dest}
if [ -e "$dest" ] || [ -L "$dest" ]; then echo 'file already exists in Downloads' >&2; exit 1; fi
tmp=$(mktemp ./.wsm-linux.XXXXXXXX)
trap 'rm -f "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
cat > "$tmp"
[ "$(wc -c < "$tmp")" -eq {bytes} ] || {{ echo 'incomplete upload' >&2; exit 1; }}
ln "$tmp" "$dest"
{launch}"#
    );
    let output = sshcmd::batch_ssh_command(cfg, name, &remote)?
        .stdin(file)
        .stdout(std::process::Stdio::null())
        .output()
        .context("cannot start ssh for upload")?;
    if !output.status.success() {
        bail!(
            "transfer to '{name}' failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let guest_path = format!("~/Downloads/{filename}");
    if ctx.json {
        util::print_json(
            &json!({ "vm": name, "path": guest_path, "bytes": bytes, "opened": open }),
        )?;
    } else {
        println!("sent to {name}:{guest_path} ({})", util::human_bytes(bytes));
    }
    Ok(0)
}

/// Extract a pulled `.app.zip` archive into `dest_dir` using `unzip`.
fn extract_archive(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    let status = std::process::Command::new("unzip")
        .arg("-oq")
        .arg(zip_path)
        .arg("-d")
        .arg(dest_dir)
        .status()
        .with_context(|| format!("cannot run unzip to extract {}", zip_path.display()))?;
    if !status.success() {
        bail!(
            "unzip failed for {} (exit {})",
            zip_path.display(),
            status.code().unwrap_or(-1)
        );
    }
    Ok(())
}

fn pull_single_app(
    cfg: &Config,
    name: &str,
    app: &str,
    root: &Path,
    export_desktop: bool,
    extract: bool,
) -> Result<(String, PathBuf, u64, Option<PathBuf>, bool)> {
    let clean = validate_app_name(app)?.to_string();
    let safe_zip = archive_filename(&clean);
    let out_path = root.join(&safe_zip);
    let quoted = util::shell_quote(&format!("{clean}.app"));
    let remote = format!(
        r#"app={quoted}; for dir in /Applications "$HOME/Applications" /System/Applications /System/Applications/Utilities; do if [ -d "$dir/$app" ]; then exec ditto -c -k --sequesterRsrc --keepParent "$dir/$app" -; fi; done; echo 'application not found' >&2; exit 2"#
    );
    let mut ssh_cmd = sshcmd::batch_ssh_command(cfg, name, &remote)?;
    let bytes = util::publish_file(&out_path, true, |tmp| {
        let output = ssh_cmd
            .stdin(std::process::Stdio::null())
            .stdout(fs::File::create(tmp)?)
            .output()
            .with_context(|| format!("cannot start ssh to pull '{clean}.app'"))?;
        let bytes = fs::metadata(tmp)?.len();
        if !output.status.success() || bytes == 0 {
            bail!(
                "failed to pull '{clean}.app' (exit {}): {}",
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(bytes)
    })?;
    let mut extracted = false;
    if extract {
        extract_archive(&out_path, root)?;
        extracted = true;
    }
    let mut desktop_file: Option<PathBuf> = None;
    if export_desktop {
        let bin = std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "wsm-linux".into());
        let apps_dir = desktop::applications_dir();
        let written =
            desktop::export_apps_to_dir(&apps_dir, name, std::slice::from_ref(&clean), &bin)?;
        desktop::refresh_desktop_database(&apps_dir);
        desktop_file = written.into_iter().next();
    }
    Ok((clean, out_path, bytes, desktop_file, extracted))
}

/// Unified handler for `wsm-linux transfer <serve|list|pull|pull-all|info|verify|cleanup>`.
pub fn cmd_transfer(ctx: &Ctx, cfg: &Config, cmd: &TransferCmd) -> Result<i32> {
    let default_dir = || {
        if cfg.share.transfer_dir.is_empty() {
            paths::data_dir().join("transfer")
        } else {
            PathBuf::from(&cfg.share.transfer_dir)
        }
    };
    match cmd {
        TransferCmd::Serve {
            dir,
            bind,
            port,
            user,
            password,
        } => {
            let root = dir.clone().unwrap_or_else(default_dir);
            fs::create_dir_all(&root)
                .with_context(|| format!("cannot create {}", root.display()))?;
            let xfer = hayate_share::TransferConfig {
                root,
                bind: bind.clone().unwrap_or_else(|| cfg.share.bind.clone()),
                port: port.unwrap_or(cfg.share.transfer_port),
                user: user.clone(),
                password: password.clone(),
            };
            let url = format!(
                "http://{}:{}/",
                if xfer.bind == "0.0.0.0" || xfer.bind == "::" {
                    "127.0.0.1"
                } else {
                    &xfer.bind
                },
                xfer.port
            );
            if ctx.json {
                util::print_json(&json!({
                    "root": xfer.root,
                    "bind": xfer.bind,
                    "port": xfer.port,
                    "auth": xfer.user.is_some(),
                    "url": url,
                    "guest_url": format!("http://10.0.2.2:{}/", xfer.port),
                }))?;
            } else {
                println!("wsm-linux transfer  dir={}", xfer.root.display());
                println!("  host   {url}");
                println!(
                    "  guest  http://10.0.2.2:{}/  (open in macOS Safari or use curl -T)",
                    xfer.port
                );
            }
            hayate_share::serve_transfer_blocking(xfer)?;
            Ok(0)
        }
        TransferCmd::List { dir } => {
            let root = dir.clone().unwrap_or_else(default_dir);
            if !root.is_dir() {
                if ctx.json {
                    util::print_json(&json!({ "dir": root, "files": [] }))?;
                } else {
                    println!(
                        "transfer folder is empty (not created yet): {}",
                        root.display()
                    );
                }
                return Ok(0);
            }
            let mut files = Vec::new();
            for entry in
                fs::read_dir(&root).with_context(|| format!("cannot read {}", root.display()))?
            {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_temp_upload_name(&name) {
                    continue;
                }
                let meta = match entry.metadata() {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    result => result?,
                };
                if meta.is_file() {
                    files.push((name, meta.len()));
                }
            }
            files.sort_by(|a, b| a.0.cmp(&b.0));
            if ctx.json {
                let arr: Vec<_> = files
                    .iter()
                    .map(|(n, s)| json!({ "name": n, "size": s }))
                    .collect();
                util::print_json(&json!({ "dir": root, "files": arr }))?;
            } else if files.is_empty() {
                println!("transfer folder is empty: {}", root.display());
            } else {
                println!("transfer files in {}:", root.display());
                for (name, size) in &files {
                    println!("  {:<40} {}", name, util::human_bytes(*size));
                }
            }
            Ok(0)
        }
        TransferCmd::Push { name, file, open } => push_file(ctx, cfg, name, file, *open),
        TransferCmd::Pull {
            name,
            app,
            dir,
            desktop,
            extract,
        } => {
            let root = dir.clone().unwrap_or_else(default_dir);
            fs::create_dir_all(&root)
                .with_context(|| format!("cannot create {}", root.display()))?;
            let (clean, out_path, bytes, desktop_file, extracted) =
                pull_single_app(cfg, name, app, &root, *desktop, *extract)?;
            if ctx.json {
                util::print_json(&json!({
                    "vm": name,
                    "app": clean,
                    "path": out_path,
                    "bytes": bytes,
                    "extracted": extracted,
                    "desktop_file": desktop_file,
                }))?;
            } else {
                println!(
                    "pulled '{clean}.app' -> {} ({})",
                    out_path.display(),
                    util::human_bytes(bytes)
                );
                if extracted {
                    println!("extracted -> {}/{clean}.app", root.display());
                }
                if let Some(df) = desktop_file {
                    println!("exported launcher -> {}", df.display());
                }
            }
            Ok(0)
        }
        TransferCmd::PullAll {
            name,
            dir,
            desktop,
            extract,
        } => {
            let root = dir.clone().unwrap_or_else(default_dir);
            fs::create_dir_all(&root)
                .with_context(|| format!("cannot create {}", root.display()))?;
            let apps = sshcmd::list_guest_apps(cfg, name, true)?;
            let mut pulled = Vec::new();
            let mut failed = Vec::new();
            for app in &apps {
                match pull_single_app(cfg, name, app, &root, *desktop, *extract) {
                    Ok((clean, out_path, bytes, desktop_file, extracted)) => {
                        if !ctx.json {
                            println!(
                                "pulled '{clean}.app' -> {} ({})",
                                out_path.display(),
                                util::human_bytes(bytes)
                            );
                        }
                        pulled.push(json!({
                            "app": clean,
                            "path": out_path,
                            "bytes": bytes,
                            "extracted": extracted,
                            "desktop_file": desktop_file,
                        }));
                    }
                    Err(e) => {
                        if !ctx.json {
                            eprintln!("skipped '{app}.app': {e}");
                        }
                        failed.push(json!({ "app": app, "error": e.to_string() }));
                    }
                }
            }
            if ctx.json {
                util::print_json(&json!({
                    "vm": name,
                    "dir": root,
                    "pulled": pulled,
                    "failed": failed,
                }))?;
            } else {
                println!(
                    "done: {} app(s) transferred, {} failed (dir={})",
                    pulled.len(),
                    failed.len(),
                    root.display()
                );
            }
            Ok(if failed.is_empty() { 0 } else { 1 })
        }
        TransferCmd::Info { dir, port } => {
            let root = dir.clone().unwrap_or_else(default_dir);
            cmd_info(ctx, &root, port.unwrap_or(cfg.share.transfer_port))
        }
        TransferCmd::Verify { dir, write } => {
            let root = dir.clone().unwrap_or_else(default_dir);
            cmd_verify(ctx, &root, *write)
        }
        TransferCmd::Cleanup { dir, max_age_s } => {
            let root = dir.clone().unwrap_or_else(default_dir);
            cmd_cleanup(ctx, &root, *max_age_s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_build_write_and_verify() {
        let dir = std::env::temp_dir().join(format!("hayate-bundle-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Raycast.app.zip"), b"fake-app-zip").unwrap();
        fs::write(dir.join("Notes.txt"), b"hello").unwrap();

        let manifest = TransferManifest::build_for_dir(&dir).unwrap();
        assert_eq!(manifest.items.len(), 2);
        let mp = manifest_path(&dir);
        manifest.write_to(&mp).unwrap();

        let loaded = TransferManifest::load_from(&mp).unwrap();
        let ok_report = loaded.verify_dir(&dir);
        assert!(ok_report.is_ok());
        assert_eq!(ok_report.verified.len(), 2);

        fs::remove_file(&mp).unwrap();
        std::os::unix::fs::symlink("Notes.txt", &mp).unwrap();
        manifest.write_to(&mp).unwrap();
        assert_eq!(fs::read(dir.join("Notes.txt")).unwrap(), b"hello");
        assert!(!mp.is_symlink());

        let mut invalid = loaded.clone();
        invalid.items[0].name = "../outside".into();
        invalid.items[1].sha256 = "01234567890é".into();
        assert_eq!(invalid.verify_dir(&dir).mismatched.len(), 2);

        // Tamper with a file to confirm mismatch detection.
        fs::write(dir.join("Notes.txt"), b"HELLO").unwrap();
        let bad_report = loaded.verify_dir(&dir);
        assert!(!bad_report.is_ok());
        assert_eq!(bad_report.mismatched.len(), 1);
        assert_eq!(bad_report.mismatched[0].name, "Notes.txt");

        fs::remove_file(dir.join("Notes.txt")).unwrap();
        std::os::unix::fs::symlink("manifest.json", dir.join("Notes.txt")).unwrap();
        assert_eq!(loaded.verify_dir(&dir).missing, ["Notes.txt"]);
        fs::remove_file(dir.join("Notes.txt")).unwrap();
        fs::write(dir.join("Notes.txt"), b"hello").unwrap();

        // Remove a file to confirm missing detection.
        fs::remove_file(dir.join("Raycast.app.zip")).unwrap();
        let miss_report = loaded.verify_dir(&dir);
        assert_eq!(miss_report.missing, vec!["Raycast.app.zip".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn software_entries_filters_properly() {
        let dir = std::env::temp_dir().join(format!("hayate-sw-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("App.app.zip"), b"1").unwrap();
        fs::write(dir.join("Tool.pkg"), b"2").unwrap();
        fs::write(dir.join("readme.md"), b"3").unwrap();
        let entries = scan_transfer_dir(&dir).unwrap();
        let sw = software_entries(&entries);
        assert_eq!(sw.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_name_validation_and_archive_naming() {
        assert_eq!(validate_app_name("Safari.app").unwrap(), "Safari");
        assert_eq!(
            validate_app_name("  Visual Studio Code  ").unwrap(),
            "Visual Studio Code"
        );
        assert_eq!(
            archive_filename("Visual Studio Code"),
            "Visual Studio Code.app.zip"
        );
        assert_ne!(archive_filename("A B"), archive_filename("A_B"));
        for bad in ["", "   ", "..", ".", "a/b", "a\\b", "foo\nbar"] {
            assert!(
                validate_app_name(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }
}
