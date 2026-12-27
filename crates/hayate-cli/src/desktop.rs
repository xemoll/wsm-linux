//! WSM-style Linux desktop launcher integration (`wsm-linux desktop`).
//!
//! Exports macOS applications as XDG `.desktop` entries under
//! `${XDG_DATA_HOME:-~/.local/share}/applications/` so Omarchy/Hyprland/rofi/wofi
//! can launch them directly via `wsm-linux open <vm> "<App>"`.
//! Every entry managed by Hayate carries `X-Hayate-VM=<name>` so `clean` never
//! touches non-Hayate `.desktop` files.

use anyhow::{anyhow, Context, Result};
use hayate_proto::config::Config;
use hayate_proto::paths;
use hayate_proto::validate_vm_name;
use serde_json::{json, Value};
use std::fs;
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
    for ch in base.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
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
    out
}

pub fn render_desktop_entry(vm_name: &str, app_name: &str, hayate_bin: &str) -> String {
    let display = app_name.strip_suffix(".app").unwrap_or(app_name);
    let esc_bin = desktop_escape(hayate_bin);
    let esc_vm = desktop_escape(vm_name);
    let esc_app = desktop_escape(display);
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Version=1.0\n\
Name={display} (macOS)\n\
GenericName=macOS Application ({vm_name})\n\
Comment=Launch {display} inside Hayate VM '{vm_name}'\n\
Exec=\"{esc_bin}\" open \"{esc_vm}\" \"{esc_app}\"\n\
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
    validate_vm_name(vm_name).map_err(|e| anyhow!(e))?;
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let mut written = Vec::new();
    for app in apps {
        let trimmed = app.trim();
        if trimmed.is_empty() {
            continue;
        }
        let filename = format!("hayate-{}-{}.desktop", vm_name, slugify(trimmed));
        let path = dir.join(filename);
        let content = render_desktop_entry(vm_name, trimmed, hayate_bin);
        fs::write(&path, content).with_context(|| format!("cannot write {}", path.display()))?;
        written.push(path);
    }
    Ok(written)
}

pub fn list_entries_in_dir(dir: &Path) -> Result<Vec<Value>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut vm = None;
        let mut app = None;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("X-Hayate-VM=") {
                vm = Some(v.trim().to_string());
            } else if let Some(a) = line.strip_prefix("X-Hayate-App=") {
                app = Some(a.trim().to_string());
            }
        }
        if let Some(vm_name) = vm {
            out.push(json!({
                "vm": vm_name,
                "app": app.unwrap_or_default(),
                "path": path,
            }));
        }
    }
    out.sort_by(|a, b| {
        a["vm"]
            .as_str()
            .cmp(&b["vm"].as_str())
            .then_with(|| a["app"].as_str().cmp(&b["app"].as_str()))
    });
    Ok(out)
}

pub fn clean_entries_in_dir(dir: &Path, vm_filter: Option<&str>) -> Result<Vec<PathBuf>> {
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
            if path.is_file() {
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
                .unwrap_or_else(|| "hayate".into());
            let apps = if !app.is_empty() {
                app.clone()
            } else {
                sshcmd::list_guest_apps(cfg, name)?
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
            let _ = paths::config_path();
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
        assert_eq!(desktop_escape("A \"B\" $C 100%"), "A \\\"B\\\" \\$C 100%%");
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
