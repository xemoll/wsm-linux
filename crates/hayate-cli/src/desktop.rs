//! WSM-style Linux desktop launcher integration (`wsm-linux desktop`).
//!
//! Exports macOS applications as XDG `.desktop` entries under
//! `${XDG_DATA_HOME:-~/.local/share}/applications/` so Omarchy/Hyprland/rofi/wofi
//! can launch them directly via `wsm-linux open <vm> "<App>"`.
//! Every entry managed by Hayate carries `X-Hayate-VM=<name>` so `clean` never
//! touches non-Hayate `.desktop` files.

use anyhow::{anyhow, bail, Context, Result};
use hayate_proto::config::Config;
use hayate_proto::paths;
use hayate_proto::validate_vm_name;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{sshcmd, util, Ctx, DesktopCmd};

pub fn applications_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("applications");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".local/share/applications")
}

/// Convert an app name like "Safari.app" or "Visual Studio Code" into a safe filename slug.
pub fn slugify(s: &str) -> String {
    let base = s.strip_suffix(".app").unwrap_or(s);
    let mut out = String::with_capacity(base.len());
    let mut last_dash = false;
    for c in base.chars().flat_map(char::to_lowercase) {
        if out.len() >= 128 {
            break;
        }
        if c.is_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "app".into()
    } else {
        out
    }
}

/// Escape an argument for use inside a `.desktop` `Exec=` double-quoted value.
pub fn desktop_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            '%' => out.push_str("%%"),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out.replace('\\', "\\\\")
}

fn launcher_command(bin: &str) -> Result<String> {
    if bin.chars().any(char::is_control) || bin.contains('=') {
        bail!("unsupported path for a desktop launcher");
    }
    let mut exec = format!("\"{}\"", desktop_escape(bin));
    let config = paths::config_path();
    for (flag, path) in [("--data-dir", paths::data_dir()), ("--config", config)] {
        if flag == "--config" && !path.is_file() {
            continue;
        }
        let value = path.to_str().context("launcher paths must be UTF-8")?;
        if value.chars().any(char::is_control) {
            bail!("invalid launcher path");
        }
        exec.push_str(&format!(" {flag} \"{}\"", desktop_escape(value)));
    }
    Ok(exec)
}

fn render_desktop_entry(vm_name: &str, app: &str, command: &str) -> String {
    let display = app.replace('\\', "\\\\");
    let esc_app = desktop_escape(app);
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Version=1.0\n\
Name={display} (macOS)\n\
GenericName=macOS Application ({vm_name})\n\
Comment=Launch {display} inside wsm-linux VM '{vm_name}'\n\
Exec={command} open --start --view {vm_name} -- \"{esc_app}\"\n\
Icon=computer\n\
Terminal=false\n\
Categories=System;Emulator;\n\
StartupNotify=false\n\
X-Hayate-VM={vm_name}\n\
X-Hayate-App={display}\n"
    )
}

pub fn export_apps_to_dir(
    dir: &Path,
    vm_name: &str,
    apps: &[String],
    hayate_bin: &str,
) -> Result<Vec<PathBuf>> {
    validate_vm_name(vm_name).map_err(anyhow::Error::msg)?;
    let command = launcher_command(hayate_bin)?;
    let mut names = HashSet::new();
    let mut selected = Vec::new();
    for app in apps {
        let trimmed = app.trim();
        let display = trimmed.strip_suffix(".app").unwrap_or(trimmed).trim();
        if display.is_empty() || app.chars().any(char::is_control) || display.contains('/') {
            bail!("invalid desktop application name");
        }
        if names.insert(display) {
            selected.push(display);
        }
    }
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let lock = fs::File::open(dir)?;
    lock.lock()?;
    let mut existing = HashMap::new();
    for entry in list_entries_in_dir(dir)? {
        if entry["vm"] == vm_name {
            existing.insert(
                entry["app"].as_str().unwrap_or_default().to_owned(),
                PathBuf::from(entry["path"].as_str().context("invalid launcher path")?),
            );
        }
    }
    let mut written = Vec::new();
    for app in selected {
        let content = render_desktop_entry(vm_name, app, &command);
        let (path, replace) = if let Some(path) = existing.remove(app) {
            (path, true)
        } else {
            let base = format!("hayate-{vm_name}-{}", slugify(app));
            let mut path = dir.join(format!("{base}.desktop"));
            let mut number = 1;
            loop {
                match path.symlink_metadata() {
                    Ok(_) => {
                        number += 1;
                        path = dir.join(format!("{base}-{number}.desktop"));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                    Err(err) => return Err(err.into()),
                }
            }
            (path, false)
        };
        if !replace || read_entry(&path).as_ref() != Some(&content) {
            util::publish_file(&path, replace, |tmp| Ok(fs::write(tmp, &content)?))?;
        }
        written.push(path);
    }
    Ok(written)
}

fn read_entry(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 65536 {
        return None;
    }
    let mut text = String::new();
    file.take(65537).read_to_string(&mut text).ok()?;
    Some(text)
}

pub fn list_entries_in_dir(dir: &Path) -> Result<Vec<Value>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let Some(file) = path.file_name().and_then(|part| part.to_str()) else {
            continue;
        };
        if !file.starts_with("hayate-")
            || !file.ends_with(".desktop")
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let Some(text) = read_entry(&path) else {
            continue;
        };
        let field = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
        let (Some(vm), Some(app)) = (field("X-Hayate-VM="), field("X-Hayate-App=")) else {
            continue;
        };
        if validate_vm_name(vm).is_err()
            || !file.starts_with(&format!("hayate-{vm}-"))
            || app.is_empty()
            || !text.starts_with("[Desktop Entry]\nType=Application\n")
            || field("Name=") != Some(format!("{app} (macOS)").as_str())
            || field("GenericName=") != Some(format!("macOS Application ({vm})").as_str())
            || !field("Exec=").is_some_and(|exec| exec.contains(" open "))
        {
            continue;
        }
        out.push(json!({"vm": vm, "app": app.replace("\\\\", "\\"), "path": path}));
    }
    out.sort_by(|left, right| {
        left["vm"]
            .as_str()
            .cmp(&right["vm"].as_str())
            .then_with(|| left["app"].as_str().cmp(&right["app"].as_str()))
    });
    Ok(out)
}

pub fn clean_entries_in_dir(dir: &Path, vm_filter: Option<&str>) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let lock = fs::File::open(dir)?;
    lock.lock()?;
    let entries = list_entries_in_dir(dir)?;
    let mut removed = Vec::new();
    for e in entries {
        let vm = e["vm"].as_str().unwrap_or("");
        if let Some(want) = vm_filter {
            if vm != want {
                continue;
            }
        }
        if let Some(p) = e["path"].as_str() {
            let path = PathBuf::from(p);
            if path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                fs::remove_file(&path)
                    .with_context(|| format!("cannot remove {}", path.display()))?;
                removed.push(path);
            }
        }
    }
    Ok(removed)
}

pub fn refresh_desktop_database(dir: &Path) {
    let _ = std::process::Command::new("update-desktop-database")
        .arg(dir)
        .output();
}

pub fn run(ctx: &Ctx, cfg: &Config, cmd: &DesktopCmd) -> Result<i32> {
    let dir = applications_dir();
    match cmd {
        DesktopCmd::Export { name, app } => {
            validate_vm_name(name).map_err(|e| anyhow!(e))?;
            let bin = std::env::current_exe()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "wsm-linux".into());
            let apps = if !app.is_empty() {
                app.clone()
            } else {
                sshcmd::list_guest_apps(cfg, name, false)?
            };
            let written = export_apps_to_dir(&dir, name, &apps, &bin)?;
            refresh_desktop_database(&dir);
            if ctx.json {
                util::print_json(&json!({
                    "vm": name,
                    "dir": dir,
                    "count": written.len(),
                    "files": written,
                }))?;
            } else {
                println!(
                    "exported {} macOS app launcher(s) for '{name}' into {}",
                    written.len(),
                    dir.display()
                );
                for p in &written {
                    println!("  {}", p.display());
                }
            }
            Ok(0)
        }
        DesktopCmd::List => {
            let entries = list_entries_in_dir(&dir)?;
            if ctx.json {
                util::print_json(&json!({ "dir": dir, "entries": entries }))?;
            } else if entries.is_empty() {
                println!("no Hayate desktop launchers found in {}", dir.display());
            } else {
                println!("wsm-linux desktop launchers ({}):", dir.display());
                for e in &entries {
                    println!(
                        "  [{}] {:<28} {}",
                        e["vm"].as_str().unwrap_or("?"),
                        e["app"].as_str().unwrap_or("?"),
                        e["path"].as_str().unwrap_or("?")
                    );
                }
            }
            Ok(0)
        }
        DesktopCmd::Clean { vm } => {
            if let Some(name) = vm {
                validate_vm_name(name).map_err(|e| anyhow!(e))?;
            }
            let removed = clean_entries_in_dir(&dir, vm.as_deref())?;
            refresh_desktop_database(&dir);
            if ctx.json {
                util::print_json(&json!({
                    "dir": dir,
                    "removed_count": removed.len(),
                    "removed": removed,
                }))?;
            } else {
                println!(
                    "removed {} Hayate desktop launcher(s) from {}",
                    removed.len(),
                    dir.display()
                );
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "hayate-desktop-test-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn slugify_and_escape_work() {
        assert_eq!(slugify("Safari.app"), "safari");
        assert_eq!(slugify("Visual Studio Code.app"), "visual-studio-code");
        assert_eq!(slugify("  !!!  "), "app");
        assert_eq!(desktop_escape("A \"B\" $C 100%"), r#"A \\"B\\" \\$C 100%%"#);
        assert_eq!(slugify("Заметки.app"), "заметки");
    }

    #[test]
    fn unicode_collisions_foreign_files_and_repeated_export() {
        let dir = temp_dir("names");
        let foreign = dir.join("hayate-demo-карты.desktop");
        fs::write(&foreign, "X-Hayate-VM=demo\nX-Hayate-App=Карты\n").unwrap();
        let linked = dir.join("hayate-demo-заметки.desktop");
        std::os::unix::fs::symlink(&foreign, &linked).unwrap();
        let names = [
            "Карты",
            "Заметки",
            "Карты.app",
            "Test X",
            "Test_X",
            "A \\ $B 100%",
            "🧩",
        ]
        .map(String::from);
        let files = export_apps_to_dir(&dir, "demo", &names, "/usr/bin/wsm-linux").unwrap();
        assert_eq!(files.len(), 6);
        assert_eq!(list_entries_in_dir(&dir).unwrap().len(), files.len());
        assert_eq!(
            files,
            export_apps_to_dir(&dir, "demo", &names, "/usr/bin/wsm-linux").unwrap()
        );
        assert!(fs::read_to_string(&files[0])
            .unwrap()
            .contains("open --start --view demo -- \"Карты\""));
        assert!(export_apps_to_dir(&dir, "demo", &["Bad\nExec=no".into()], "bin").is_err());
        assert_eq!(clean_entries_in_dir(&dir, None).unwrap().len(), 6);
        assert!(linked.is_symlink());
        assert_eq!(
            fs::read_to_string(&foreign).unwrap(),
            "X-Hayate-VM=demo\nX-Hayate-App=Карты\n"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn export_list_and_safe_clean() {
        let dir = temp_dir("lifecycle");
        // Non-Hayate file must never be deleted by clean.
        let foreign = dir.join("firefox.desktop");
        fs::write(&foreign, "[Desktop Entry]\nName=Firefox\n").unwrap();

        let written = export_apps_to_dir(
            &dir,
            "macos",
            &["Safari.app".into(), "Xcode.app".into()],
            "/usr/local/bin/hayate",
        )
        .unwrap();
        assert_eq!(written.len(), 2);

        let other = export_apps_to_dir(
            &dir,
            "work",
            &["Terminal.app".into()],
            "/usr/local/bin/hayate",
        )
        .unwrap();
        assert_eq!(other.len(), 1);

        let all = list_entries_in_dir(&dir).unwrap();
        assert_eq!(all.len(), 3);

        // Clean only "macos".
        let removed = clean_entries_in_dir(&dir, Some("macos")).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(foreign.is_file());
        assert_eq!(list_entries_in_dir(&dir).unwrap().len(), 1);

        // Clean remaining.
        let removed2 = clean_entries_in_dir(&dir, None).unwrap();
        assert_eq!(removed2.len(), 1);
        assert!(foreign.is_file());

        let _ = fs::remove_dir_all(&dir);
    }
}
