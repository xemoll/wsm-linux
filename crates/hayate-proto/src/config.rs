//! User configuration (`config.toml`). Missing file yields sensible defaults;
//! typos are rejected thanks to `deny_unknown_fields`.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

pub const PROFILES: &[&str] = &["kaze", "hayate", "shizuku"];
pub const GPU_MODELS: &[&str] = &["vmware-svga", "std", "none"];
pub const CACHE_MODES: &[&str] = &["auto", "none", "writeback", "unsafe"];
pub const AIO_MODES: &[&str] = &["auto", "io_uring", "threads"];
pub const DISK_BUSES: &[&str] = &["sata", "nvme", "virtio"];
pub const CPU_MODELS: &[&str] = &["macos", "host"];
pub const AUDIO_BACKENDS: &[&str] = &["auto", "pipewire", "pa", "alsa", "none"];
pub const AUDIO_DEVICES: &[&str] = &["usb-audio", "hda", "both"];
pub const DISPLAY_MODES: &[&str] = &["vnc", "gtk", "sdl"];
pub const MOUSE_MODES: &[&str] = &["tablet", "mouse", "both"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SshConfig {
    /// Account used inside the macOS guest.
    pub user: String,
    /// SSH port inside the guest (host side is `Config::ssh_port`).
    pub port: u16,
    /// Private key used for key-based login; empty means the generated asset key.
    pub identity: String,
    /// Connection timeout in seconds for `hayate ssh` helpers.
    pub connect_timeout_s: u64,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            user: "hayate".into(),
            port: 22,
            identity: String::new(),
            connect_timeout_s: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShareConfig {
    pub bind: String,
    pub port: u16,
    /// Directory exported over WebDAV; empty means `<data>/share`.
    pub root: String,
    pub read_only: bool,
    /// Dedicated port for the streaming app/file transfer server (`http://10.0.2.2:<port>/`).
    pub transfer_port: u16,
    /// Directory for received/shared apps on the transfer server; empty means `<data>/transfer`.
    pub transfer_dir: String,
}

impl Default for ShareConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1".into(),
            port: 8080,
            root: String::new(),
            read_only: false,
            transfer_port: 8088,
            transfer_dir: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub profile: String,
    pub cpus: i64,
    pub memory_mib: i64,
    pub gpu: String,
    /// Display resolution WxH (e.g. "1920x1080"); applied via VGA EDID/xres/yres.
    pub resolution: String,
    pub vnc: String,
    pub ssh_port: u16,
    /// -1 auto, 0 off, 1 on.
    pub audio: i64,
    /// Host audio backend: auto, pipewire, pa, alsa, none.
    pub audio_backend: String,
    /// Guest audio device: usb-audio (native speaker+mic), hda, or both.
    pub audio_device: String,
    /// Display frontend: vnc, gtk, or sdl.
    pub display: String,
    /// Optional QEMU keymap (-k LAYOUT), e.g. "en-us" or "ru".
    pub keymap: String,
    /// Guest pointing device: tablet (absolute), mouse (relative), or both.
    pub mouse: String,
    /// -1 auto, 0 off, 1 force.
    pub hugepages: i64,
    pub cache: String,
    pub aio: String,
    pub disk_bus: String,
    pub cpu_model: String,
    /// Override the QEMU binary; empty means auto-detect.
    pub qemu_bin: String,
    pub extra_args: Vec<String>,
    pub ssh: SshConfig,
    pub share: ShareConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            profile: "kaze".into(),
            cpus: 0,
            memory_mib: 0,
            gpu: "vmware-svga".into(),
            resolution: "1920x1080".into(),
            vnc: "127.0.0.1:0".into(),
            ssh_port: 2222,
            audio: -1,
            audio_backend: "auto".into(),
            audio_device: "usb-audio".into(),
            display: "vnc".into(),
            keymap: String::new(),
            mouse: "tablet".into(),
            hugepages: -1,
            cache: "auto".into(),
            aio: "auto".into(),
            disk_bus: "sata".into(),
            cpu_model: "macos".into(),
            qemu_bin: String::new(),
            extra_args: Vec::new(),
            ssh: SshConfig::default(),
            share: ShareConfig::default(),
        }
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Parse(toml::de::Error),
    Missing(String),
    Invalid(Vec<String>),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "cannot read configuration: {e}"),
            ConfigError::Parse(e) => write!(f, "invalid configuration: {e}"),
            ConfigError::Missing(p) => write!(f, "configuration file not found: {p}"),
            ConfigError::Invalid(v) => write!(f, "invalid configuration: {}", v.join("; ")),
        }
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    /// Load from an explicit path (must exist) or the default path (optional).
    pub fn load(explicit: Option<&Path>) -> Result<Config, ConfigError> {
        let path = match explicit {
            Some(p) => p.to_path_buf(),
            None => crate::paths::config_path(),
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if explicit.is_some() {
                    return Err(ConfigError::Missing(path.display().to_string()));
                }
                return Ok(Config::default());
            }
            Err(e) => return Err(ConfigError::Io(e)),
        };
        let cfg: Config = toml::from_str(&text).map_err(ConfigError::Parse)?;
        cfg.validate().map_err(ConfigError::Invalid)?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errs = Vec::new();
        if !PROFILES.contains(&self.profile.as_str()) {
            errs.push(format!(
                "profile '{}' is not one of {}",
                self.profile,
                PROFILES.join(", ")
            ));
        }
        if !(0..=128).contains(&self.cpus) {
            errs.push("cpus must be 0 (auto) or 1..=128".into());
        }
        if !(0..=1_048_576).contains(&self.memory_mib) {
            errs.push("memory_mib must be 0 (auto) or 256..=1048576".into());
        }
        if self.memory_mib != 0 && self.memory_mib < 256 {
            errs.push("memory_mib must be at least 256 MiB".into());
        }
        if !GPU_MODELS.contains(&self.gpu.as_str()) {
            errs.push(format!("gpu must be one of {}", GPU_MODELS.join(", ")));
        }
        if !self.resolution.is_empty() {
            let valid = self
                .resolution
                .split_once(['x', 'X'])
                .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
                .is_some_and(|(w, h)| (640..=7680).contains(&w) && (480..=4320).contains(&h));
            if !valid {
                errs.push("resolution must be WxH (e.g. 1920x1080)".into());
            }
        }
        if !CACHE_MODES.contains(&self.cache.as_str()) {
            errs.push(format!("cache must be one of {}", CACHE_MODES.join(", ")));
        }
        if !AIO_MODES.contains(&self.aio.as_str()) {
            errs.push(format!("aio must be one of {}", AIO_MODES.join(", ")));
        }
        if !DISK_BUSES.contains(&self.disk_bus.as_str()) {
            errs.push(format!("disk_bus must be one of {}", DISK_BUSES.join(", ")));
        }
        if !CPU_MODELS.contains(&self.cpu_model.as_str()) {
            errs.push(format!(
                "cpu_model must be one of {}",
                CPU_MODELS.join(", ")
            ));
        }
        if ![-1, 0, 1].contains(&self.audio) {
            errs.push("audio must be -1 (auto), 0 (off) or 1 (on)".into());
        }
        if !AUDIO_BACKENDS.contains(&self.audio_backend.as_str()) {
            errs.push(format!(
                "audio_backend must be one of {}",
                AUDIO_BACKENDS.join(", ")
            ));
        }
        if !AUDIO_DEVICES.contains(&self.audio_device.as_str()) {
            errs.push(format!(
                "audio_device must be one of {}",
                AUDIO_DEVICES.join(", ")
            ));
        }
        if !DISPLAY_MODES.contains(&self.display.as_str()) {
            errs.push(format!(
                "display must be one of {}",
                DISPLAY_MODES.join(", ")
            ));
        }
        if !MOUSE_MODES.contains(&self.mouse.as_str()) {
            errs.push(format!("mouse must be one of {}", MOUSE_MODES.join(", ")));
        }
        if self.keymap.contains([' ', '\n', '\t']) {
            errs.push("keymap must not contain whitespace".into());
        }
        if ![-1, 0, 1].contains(&self.hugepages) {
            errs.push("hugepages must be -1 (auto), 0 (off) or 1 (force)".into());
        }
        if self.ssh_port == 0 {
            errs.push("ssh_port must be in 1..=65535".into());
        }
        if self.ssh.port == 0 {
            errs.push("ssh.port must be in 1..=65535".into());
        }
        if self.share.transfer_port == 0 {
            errs.push("share.transfer_port must be in 1..=65535".into());
        }
        if self.vnc.contains([' ', '\n', '\t']) {
            errs.push("vnc must not contain whitespace".into());
        }
        if self.ssh.user.is_empty()
            || !self
                .ssh
                .user
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
        {
            errs.push("ssh.user must be a valid account name".into());
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs)
        }
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_else(|_| String::new())
    }

    /// Documented template written by `hayate config init`.
    pub fn template() -> String {
        r#"# Hayate configuration -- macOS on Linux at wind speed.
# Every key shown below is the built-in default; delete what you don't need.

# VM profile: "kaze" (balanced, default), "hayate" (fast: pin emulator/iothreads
# away from vCPU cores), "shizuku" (low memory, 2 vCPUs, 4 GiB).
profile = "kaze"
# vCPUs (0 = profile default: leave 1 core at 4–7 available cores, 2 at 8+).
cpus = 0
# Guest RAM in MiB (0 = profile default, clamped to what the host can spare).
memory_mib = 0
# Display adapter: "vmware-svga" (macOS has a driver for it), "std" or "none".
gpu = "vmware-svga"
# Preferred display resolution (WxH, e.g. "1920x1080"). Applied via EDID/xres/yres when gpu = "std".
resolution = "1920x1080"
# VNC listen address; set to "" to disable the graphical console.
vnc = "127.0.0.1:0"
# Host port forwarded to guest SSH (127.0.0.1 only).
ssh_port = 2222
# Audio: -1 auto, 0 off, 1 on.
audio = -1
# Audio backend: "auto", "pipewire", "pa", "alsa", or "none".
audio_backend = "auto"
# Guest audio device: "usb-audio" (native macOS speaker + mic), "hda", or "both".
audio_device = "usb-audio"
# Display frontend: "vnc" (headless), "gtk" (native window), or "sdl".
display = "vnc"
# Optional QEMU keymap (-k LAYOUT), e.g. "en-us" or "ru" (empty = auto).
keymap = ""
# Pointer mode: "tablet" (absolute pointer + scroll wheel via usb-tablet; default), "mouse" (relative), or "both".
# Avoid "both": QEMU makes the relative usb-mouse current and the pointer drifts.
mouse = "tablet"
# Hugepages: -1 auto, 0 off, 1 prefer (falls back to RAM if unavailable).
hugepages = -1
# Disk cache: "auto" uses "writeback". "none" requires direct I/O. Avoid "unsafe".
cache = "auto"
# Async I/O: "auto" tests io_uring on SSD/NVMe and otherwise uses threads.
aio = "auto"
# Guest disk bus: "sata" (default), "nvme" or "virtio". Independent of the host drive.
disk_bus = "sata"
# CPU model presented to macOS: "macos" (Skylake-Client mask) or "host" (experimental).
cpu_model = "macos"
# QEMU binary override (empty = auto-detect qemu-system-x86_64).
qemu_bin = ""
# Extra arguments appended verbatim to QEMU.
extra_args = []

[ssh]
user = "hayate"
port = 22
# Empty = generated key in <data>/assets/ssh/id_ed25519.
identity = ""
connect_timeout_s = 5

[share]
bind = "127.0.0.1"
port = 8080
# Empty = <data>/share.
root = ""
read_only = false
# Dedicated streaming app/file transfer port (guest reaches http://10.0.2.2:8088/).
transfer_port = 8088
# Empty = <data>/transfer.
transfer_dir = ""
"#
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        assert!(Config::default().validate().is_ok());
    }

    #[test]
    fn template_roundtrips() {
        let cfg: Config = toml::from_str(&Config::template()).unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn unknown_key_is_rejected() {
        let err = toml::from_str::<Config>("profle = \"kaze\"").unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    #[test]
    fn nvme_disk_bus_is_valid() {
        let c = Config {
            disk_bus: "nvme".into(),
            ..Default::default()
        };
        assert!(c.validate().is_ok());
    }

    #[test]
    fn bad_values_are_reported() {
        let c = Config {
            profile: "rocket".into(),
            cache: "max".into(),
            ssh_port: 0,
            ssh: SshConfig {
                port: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let errs = c.validate().unwrap_err();
        assert_eq!(errs.len(), 4, "{errs:?}");
    }

    #[test]
    fn transfer_port_validation_and_roundtrip() {
        let mut c = Config::default();
        c.share.transfer_port = 0;
        assert!(c.validate().is_err());

        c.share.transfer_port = 9090;
        c.share.transfer_dir = "/tmp/hayate-apps".into();
        let back: Config = toml::from_str(&c.to_toml()).unwrap();
        assert_eq!(back.share.transfer_port, 9090);
        assert_eq!(back.share.transfer_dir, "/tmp/hayate-apps");
    }

    #[test]
    fn toml_output_reparses() {
        let mut c = Config {
            extra_args: vec!["-device".into(), "virtio-rng-pci".into()],
            memory_mib: 6144,
            ..Default::default()
        };
        c.ssh.user = "demo".into();
        let back: Config = toml::from_str(&c.to_toml()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn audio_display_input_validation_and_roundtrip() {
        let mut c = Config {
            audio_backend: "oss".into(),
            audio_device: "ac97".into(),
            display: "rdp".into(),
            keymap: "en us".into(),
            mouse: "trackball".into(),
            ..Default::default()
        };
        let errs = c.validate().unwrap_err();
        assert_eq!(errs.len(), 5, "{errs:?}");

        c.audio_backend = "pipewire".into();
        c.audio_device = "usb-audio".into();
        c.display = "gtk".into();
        c.keymap = "en-us".into();
        c.mouse = "both".into();
        assert!(c.validate().is_ok());
        let back: Config = toml::from_str(&c.to_toml()).unwrap();
        assert_eq!(back.audio_backend, "pipewire");
        assert_eq!(back.audio_device, "usb-audio");
        assert_eq!(back.display, "gtk");
        assert_eq!(back.keymap, "en-us");
        assert_eq!(back.mouse, "both");
    }
}
