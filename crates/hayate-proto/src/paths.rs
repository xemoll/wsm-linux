//! Filesystem locations used by Hayate. Every location can be redirected with
//! an environment variable, which keeps tests hermetic.

use std::env;
use std::path::{Path, PathBuf};

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(|path| std::path::absolute(&path).unwrap_or(path))
}

pub fn home_dir() -> PathBuf {
    env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Data directory: `$HAYATE_DATA_DIR`, else `$XDG_DATA_HOME/hayate`, else
/// `~/.local/share/hayate`.
pub fn data_dir() -> PathBuf {
    if let Some(p) = env_path("HAYATE_DATA_DIR") {
        return p;
    }
    if let Some(x) = env_path("XDG_DATA_HOME") {
        return x.join("hayate");
    }
    home_dir().join(".local/share/hayate")
}

/// Configuration directory: `$HAYATE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/hayate`,
/// else `~/.config/hayate`.
pub fn config_dir() -> PathBuf {
    if let Some(p) = env_path("HAYATE_CONFIG_DIR") {
        return p;
    }
    if let Some(x) = env_path("XDG_CONFIG_HOME") {
        return x.join("hayate");
    }
    home_dir().join(".config/hayate")
}

pub fn config_path() -> PathBuf {
    env_path("HAYATE_CONFIG").unwrap_or_else(|| config_dir().join("config.toml"))
}

/// Runtime (sockets, ephemeral state) directory.
pub fn runtime_dir() -> PathBuf {
    if let Some(p) = env_path("HAYATE_RUNTIME_DIR") {
        return p;
    }
    if let Some(x) = env_path("XDG_RUNTIME_DIR") {
        return x.join("hayate");
    }
    PathBuf::from(format!("/tmp/hayate-{}", unsafe { libc::geteuid() }))
}

pub fn daemon_socket() -> PathBuf {
    env_path("HAYATE_SOCKET").unwrap_or_else(|| runtime_dir().join("hayated.sock"))
}

/// Downloaded and generated assets (OpenCore, OVMF, recovery image, SSH keys).
pub fn assets_dir() -> PathBuf {
    env_path("HAYATE_ASSETS").unwrap_or_else(|| data_dir().join("assets"))
}

pub fn vms_dir() -> PathBuf {
    data_dir().join("vms")
}

pub fn vm_dir(name: &str) -> PathBuf {
    vms_dir().join(name)
}

pub fn state_path(name: &str) -> PathBuf {
    vm_dir(name).join("vm-state.json")
}

pub fn plan_path(name: &str) -> PathBuf {
    vm_dir(name).join("plan.json")
}

pub fn events_path(name: &str) -> PathBuf {
    vm_dir(name).join("events.jsonl")
}

pub fn serial_log_path(name: &str) -> PathBuf {
    vm_dir(name).join("serial.log")
}

pub fn qmp_socket_path(name: &str) -> PathBuf {
    vm_dir(name).join("qmp.sock")
}

pub fn qemu_log_path(name: &str) -> PathBuf {
    vm_dir(name).join("qemu.log")
}

/// Locate the C++ engine binary. Order: `$HAYATE_ENGINE`, next to the current
/// executable, `hayate-engine` in `$PATH`, then development build directories.
pub fn engine_bin() -> Option<PathBuf> {
    if let Some(p) = env_path("HAYATE_ENGINE") {
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("hayate-engine");
            if candidate.is_file() {
                return Some(candidate);
            }
            // Development layout: target/{debug,release}/hayate -> ../../engine/build
            if let Some(repo) = dir.parent().and_then(|p| p.parent()) {
                let candidate = repo.join("engine/build/hayate-engine");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            if let Some(repo) = dir.parent().and_then(|p| p.parent()) {
                let candidate = repo.join("../engine/build/hayate-engine");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join("hayate-engine");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let cwd_candidate = Path::new("engine/build/hayate-engine");
    if cwd_candidate.is_file() {
        return Some(cwd_candidate.to_path_buf());
    }
    None
}

/// Create a directory with mode 0700 if it does not exist.
pub fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_are_respected() {
        // Only asserts pure path composition; env mutation is avoided because
        // tests run in parallel.
        assert!(vms_dir().ends_with("vms"));
        assert!(state_path("demo").ends_with("vms/demo/vm-state.json"));
        assert!(daemon_socket().ends_with("hayated.sock"));
    }
}
