//! Human-readable analysis of a VM `plan.json` document: feature extraction,
//! optimisation hints, security checks and semantic diffing of two plans.
//! Used by `hayate plan --explain`, `hayate plan-audit` and the TUI details pane.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Features detected from a plan's metadata and QEMU argv.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanFeatures {
    pub name: String,
    pub profile: String,
    pub vcpus: i64,
    pub memory_mib: i64,
    pub ssh_port: i64,
    pub kvm: bool,
    pub hv_tlb: bool,
    pub avx2: bool,
    pub hugepages: bool,
    pub mem_prealloc: bool,
    pub disk_bus: String,
    pub cache: String,
    pub aio: String,
    pub gpu: String,
    pub display: String,
    pub mouse: String,
    pub keymap: String,
    pub audio: bool,
    pub net_hostfwd_loopback: bool,
    pub net_hostfwd_external: bool,
    pub usb_kbd: bool,
    pub usb_tablet: bool,
    pub qmp_socket: bool,
    pub serial_log: bool,
    pub rng: bool,
    pub balloon: bool,
}

/// Extract the string QEMU argv from a plan object, ignoring malformed items.
pub fn argv_strings(plan: &Value) -> Vec<String> {
    plan.get("argv")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub fn guest_ssh_port(plan: &Value) -> u64 {
    plan.get("guest_ssh_port")
        .and_then(Value::as_u64)
        .unwrap_or(22)
}

impl PlanFeatures {
    /// Extract features from a parsed plan object. Unknown shapes yield the
    /// default value rather than an error; callers can check `is_empty`.
    pub fn from_plan(plan: &Value) -> Self {
        let s = |key: &str| {
            plan.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let n = |key: &str| plan.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
        let mut f = PlanFeatures {
            name: s("name"),
            profile: s("profile"),
            vcpus: n("vcpus"),
            memory_mib: n("memory_mib"),
            ssh_port: n("ssh_port"),
            disk_bus: s("disk_bus"),
            cache: s("cache"),
            aio: s("aio"),
            gpu: s("gpu"),
            display: s("display"),
            mouse: s("mouse"),
            keymap: s("keymap"),
            audio: plan.get("audio").and_then(|v| v.as_bool()).unwrap_or(false),
            hugepages: plan["memory_backend"]["hugepages"] == true,
            ..Default::default()
        };
        let argv = argv_strings(plan);
        for (i, arg) in argv.iter().enumerate() {
            let next = argv.get(i + 1).map(|s| s.as_str()).unwrap_or("");
            match arg.as_str() {
                "-enable-kvm" | "-accel" => f.kvm |= arg == "-enable-kvm" || next.contains("kvm"),
                "-cpu" => {
                    f.avx2 = next.starts_with("Skylake");
                    for field in next.split(',') {
                        match field {
                            "+avx2" | "avx2=on" => f.avx2 = true,
                            "-avx2" | "avx2=off" => f.avx2 = false,
                            "+hv-tlbflush" | "hv-tlbflush=on" => f.hv_tlb = true,
                            "-hv-tlbflush" | "hv-tlbflush=off" => f.hv_tlb = false,
                            _ => {}
                        }
                    }
                }
                "-mem-prealloc" => f.mem_prealloc = true,
                "-object" => {
                    f.balloon |= next.contains("balloon");
                    f.mem_prealloc |= next.starts_with("memory-backend-")
                        && next.split(',').any(|field| field == "prealloc=on");
                }
                "-device" => {
                    if next.contains("virtio-balloon") {
                        f.balloon = true;
                    }
                    if next.split(',').next() == Some("usb-kbd") {
                        f.usb_kbd = true;
                    }
                    if next.contains("virtio-rng") {
                        f.rng = true;
                    }
                }
                "-usb-kbd" => f.usb_kbd = true,
                "-chardev" | "-serial" => f.serial_log |= next.contains("file"),
                "-qmp" => f.qmp_socket |= next.contains("unix") || next.contains("server"),
                "-netdev" => {
                    if next.contains("hostfwd=tcp:127.0.0.1:") {
                        f.net_hostfwd_loopback = true;
                    } else if next.contains("hostfwd=tcp:0.0.0.0:")
                        || next.contains("hostfwd=tcp::")
                    {
                        f.net_hostfwd_external = true;
                    }
                }
                _ => {
                    if arg.contains("hugepages=yes") {
                        f.hugepages = true;
                    }
                }
            }
        }
        if let Some(flags) = plan.get("features").and_then(|v| v.as_object()) {
            if flags.get("hugepages").and_then(|v| v.as_bool()) == Some(true) {
                f.hugepages = true;
            }
            if flags.get("tlb").and_then(|v| v.as_bool()) == Some(true) {
                f.hv_tlb = true;
            }
        }
        f
    }

    /// True when the plan had neither metadata nor argv.
    pub fn is_empty(&self) -> bool {
        self.name.is_empty()
            && self.profile.is_empty()
            && self.vcpus == 0
            && self.memory_mib == 0
            && self.disk_bus.is_empty()
    }

    /// A compact one-line summary of the plan.
    pub fn headline(&self) -> String {
        format!(
            "{} · {} · {} vCPU · {} MiB · {}/{} · {} · display {} · gpu {}",
            if self.name.is_empty() {
                "(unnamed)"
            } else {
                &self.name
            },
            if self.profile.is_empty() {
                "custom"
            } else {
                &self.profile
            },
            self.vcpus,
            self.memory_mib,
            if self.disk_bus.is_empty() {
                "?"
            } else {
                &self.disk_bus
            },
            if self.cache.is_empty() {
                "?"
            } else {
                &self.cache
            },
            if self.aio.is_empty() { "?" } else { &self.aio },
            if self.display.is_empty() {
                "?"
            } else {
                &self.display
            },
            if self.gpu.is_empty() { "?" } else { &self.gpu },
        )
    }
}

/// Severity of an optimisation or security hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HintLevel {
    Info,
    Advice,
    Warning,
}

impl HintLevel {
    pub fn label(self) -> &'static str {
        match self {
            HintLevel::Info => "info",
            HintLevel::Advice => "advice",
            HintLevel::Warning => "warning",
        }
    }
}

/// One actionable finding about a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hint {
    pub level: HintLevel,
    pub code: &'static str,
    pub message: String,
}

/// Produces optimisation and security hints from extracted features.
pub fn hints(f: &PlanFeatures) -> Vec<Hint> {
    let mut out = Vec::new();
    if !f.kvm {
        out.push(Hint {
            level: HintLevel::Warning,
            code: "no-kvm",
            message: "KVM acceleration was not detected in argv; macOS guests need -enable-kvm"
                .into(),
        });
    }
    if !f.avx2 && f.vcpus > 0 {
        out.push(Hint {
            level: HintLevel::Advice,
            code: "no-avx2",
            message:
                "AVX2 is not confirmed by this plan; check host CPU support with wsm-linux doctor"
                    .into(),
        });
    }
    if !f.hugepages && f.memory_mib >= 4096 {
        out.push(Hint {
            level: HintLevel::Info,
            code: "hugepages",
            message: "regular RAM: check existing hugepages with wsm-linux memory; reserving new pages leaves less RAM for other apps".into(),
        });
    }
    if f.cache == "unsafe" {
        out.push(Hint {
            level: HintLevel::Warning,
            code: "cache-unsafe",
            message: "disk cache=unsafe risks corruption on host crash; prefer writeback/none"
                .into(),
        });
    }
    if f.net_hostfwd_external {
        out.push(Hint {
            level: HintLevel::Warning,
            code: "hostfwd-exposed",
            message: "SSH hostfwd is bound to a non-loopback address; bind 127.0.0.1 instead"
                .into(),
        });
    }
    if !f.net_hostfwd_loopback && f.ssh_port > 0 {
        out.push(Hint {
            level: HintLevel::Info,
            code: "no-hostfwd",
            message: "plan sets ssh_port but argv has no matching loopback hostfwd rule".into(),
        });
    }
    if f.audio && f.profile == "kaze" {
        out.push(Hint {
            level: HintLevel::Info,
            code: "audio-profile",
            message: "if you do not need sound, use --audio-off when creating the plan".into(),
        });
    }
    if !f.qmp_socket {
        out.push(Hint {
            level: HintLevel::Advice,
            code: "no-qmp",
            message: "no QMP unix socket detected; power and keyboard control will be unavailable"
                .into(),
        });
    }
    if !f.serial_log {
        out.push(Hint {
            level: HintLevel::Info,
            code: "no-serial-log",
            message: "no serial log file detected; boot failures are harder to diagnose".into(),
        });
    }
    out.sort_by(|a, b| b.level.cmp(&a.level).then_with(|| a.code.cmp(b.code)));
    out
}

/// A field-level difference between two plans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub field: String,
    pub before: String,
    pub after: String,
}

/// Compare two plans across common metadata fields and argv length.
pub fn diff_plans(before: &Value, after: &Value) -> Vec<Change> {
    let a = PlanFeatures::from_plan(before);
    let b = PlanFeatures::from_plan(after);
    let mut changes = Vec::new();
    let mut push = |field: &str, x: String, y: String| {
        if x != y {
            changes.push(Change {
                field: field.to_string(),
                before: x,
                after: y,
            });
        }
    };
    push("name", a.name, b.name);
    push("profile", a.profile, b.profile);
    push("vcpus", a.vcpus.to_string(), b.vcpus.to_string());
    push(
        "memory_mib",
        a.memory_mib.to_string(),
        b.memory_mib.to_string(),
    );
    push("ssh_port", a.ssh_port.to_string(), b.ssh_port.to_string());
    push(
        "guest_ssh_port",
        guest_ssh_port(before).to_string(),
        guest_ssh_port(after).to_string(),
    );
    push("disk_bus", a.disk_bus, b.disk_bus);
    push("cache", a.cache, b.cache);
    push("aio", a.aio, b.aio);
    push("gpu", a.gpu, b.gpu);
    push("display", a.display, b.display);
    push("mouse", a.mouse, b.mouse);
    push("keymap", a.keymap, b.keymap);
    push("audio", a.audio.to_string(), b.audio.to_string());
    let list_before = argv_strings(before);
    let list_after = argv_strings(after);
    if list_before != list_after {
        changes.push(Change {
            field: "argv".into(),
            before: format!("{} args", list_before.len()),
            after: format!("{} args", list_after.len()),
        });
    }
    changes
}

/// Render a report (headline, hints, argv preview) as plain text lines.
pub fn render_report(f: &PlanFeatures, argv: &[String]) -> Vec<String> {
    let mut lines = vec![f.headline(), String::new(), "Hints:".to_string()];
    let h = hints(f);
    if h.is_empty() {
        lines.push("  (none — plan looks well tuned)".into());
    } else {
        for hint in h {
            lines.push(format!(
                "  [{}] {}: {}",
                hint.level.label(),
                hint.code,
                hint.message
            ));
        }
    }
    lines.push(String::new());
    lines.push(format!("QEMU argv ({} args):", argv.len()));
    for chunk in argv.chunks(4) {
        lines.push(format!("  {}", chunk.join(" ")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_plan() -> Value {
        json!({
            "name": "macos",
            "profile": "hayate",
            "vcpus": 4,
            "memory_mib": 8192,
            "ssh_port": 2222,
            "disk_bus": "virtio",
            "cache": "none",
            "aio": "io_uring",
            "gpu": "vmware-svga",
            "display": "vnc",
            "mouse": "tablet",
            "keymap": "en-us",
            "audio": true,
            "argv": [
                "-enable-kvm",
                "-cpu", "Skylake-Client,hv-tlbflush=on,avx2=on",
                "-m", "8192",
                "-device", "virtio-balloon-pci",
                "-device", "qemu-xhci,id=xhci",
                "-device", "usb-kbd,bus=xhci.0",
                "-device", "virtio-rng-pci",
                "-netdev", "user,hostfwd=tcp:127.0.0.1:2222-:22",
                "-qmp", "unix:qmp.sock,server,nowait",
                "-serial", "file:serial.log"
            ]
        })
    }

    #[test]
    fn extracts_features_from_sample_plan() {
        let f = PlanFeatures::from_plan(&sample_plan());
        assert_eq!(f.name, "macos");
        assert_eq!(f.vcpus, 4);
        assert_eq!(f.memory_mib, 8192);
        assert!(f.kvm);
        assert!(f.avx2);
        assert!(f.hv_tlb);
        assert!(f.balloon);
        assert!(f.rng);
        assert!(f.usb_kbd);
        assert!(f.net_hostfwd_loopback);
        assert!(!f.net_hostfwd_external);
        assert!(f.qmp_socket);
        assert!(f.serial_log);
        assert!(f.headline().contains("hayate"));
        assert!(!f.is_empty());
        assert!(PlanFeatures::from_plan(&json!({})).is_empty());
    }

    #[test]
    fn reads_effective_cpu_and_memory_flags() {
        let features = PlanFeatures::from_plan(&json!({
            "memory_backend": {"kind":"hugepages", "hugepages":true},
            "argv": ["-cpu", "Skylake-Client,-avx2,-hv-tlbflush",
                     "-object", "memory-backend-file,id=ram,prealloc=on",
                     "-device", "qemu-xhci,id=xhci"]
        }));
        assert!(!features.avx2 && !features.hv_tlb && !features.usb_kbd);
        assert!(features.hugepages && features.mem_prealloc);
    }

    #[test]
    fn hints_flag_problems_and_good_plans() {
        let good = PlanFeatures::from_plan(&sample_plan());
        let hints_good = hints(&good);
        for h in &hints_good {
            assert_ne!(h.code, "no-kvm");
            assert_ne!(h.code, "hostfwd-exposed");
            assert_ne!(h.code, "no-qmp");
        }
        let empty = PlanFeatures::default();
        let bad = hints(&empty);
        let codes: Vec<&str> = bad.iter().map(|h| h.code).collect();
        assert!(codes.contains(&"no-kvm"));
        assert!(codes.contains(&"no-qmp"));
        assert!(codes.contains(&"no-serial-log"));
        assert_eq!(bad[0].level, HintLevel::Warning);
    }

    #[test]
    fn warns_about_unsafe_cache_and_exposed_hostfwd() {
        let plan = json!({
            "name": "x", "vcpus": 2, "memory_mib": 4096,
            "disk_bus": "virtio", "cache": "unsafe", "aio": "threads",
            "argv": ["-netdev", "user,hostfwd=tcp:0.0.0.0:2222-:22"]
        });
        let f = PlanFeatures::from_plan(&plan);
        assert!(f.net_hostfwd_external);
        let codes: Vec<&str> = hints(&f).iter().map(|h| h.code).collect();
        assert!(codes.contains(&"hostfwd-exposed"));
        assert!(codes.contains(&"cache-unsafe"));
        assert!(codes.contains(&"hugepages"));
    }

    #[test]
    fn diff_reports_changed_and_argv_fields() {
        let a = sample_plan();
        let mut b = sample_plan();
        b["vcpus"] = json!(8);
        b["memory_mib"] = json!(16384);
        b["guest_ssh_port"] = json!(3022);
        b["argv"].as_array_mut().unwrap().push(json!("-snapshot"));
        let changes = diff_plans(&a, &b);
        let fields: Vec<&str> = changes.iter().map(|c| c.field.as_str()).collect();
        assert!(fields.contains(&"vcpus"));
        assert!(fields.contains(&"memory_mib"));
        assert!(fields.contains(&"guest_ssh_port"));
        assert!(fields.contains(&"argv"));
        assert!(!fields.contains(&"name"));
        assert_eq!(diff_plans(&a, &a), Vec::new());
    }

    #[test]
    fn report_renders_hints_and_argv() {
        let plan = sample_plan();
        let f = PlanFeatures::from_plan(&plan);
        let argv: Vec<String> = plan["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let text = render_report(&f, &argv).join("\n");
        assert!(text.contains(&format!("QEMU argv ({} args)", argv.len())));
        assert!(text.contains("Hints:"));
        let sparse = render_report(&PlanFeatures::from_plan(&json!({})), &[]);
        assert!(sparse.iter().any(|l| l.contains("no-kvm")));
    }
}
