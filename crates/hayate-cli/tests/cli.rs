//! Black-box integration tests for the `hayate` binary.
//!
//! Every test runs the real CLI in a subprocess with an isolated temporary
//! `HAYATE_DATA_DIR` and `HAYATE_CONFIG`, so no host configuration or VM is
//! touched.

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "hayate-cli-it-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create sandbox");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_wsm-linux"))
            .args(args)
            .env("HAYATE_DATA_DIR", self.dir.join("data"))
            .env("HAYATE_CONFIG", self.dir.join("config.toml"))
            .env_remove("HAYATE_ENGINE")
            .output()
            .expect("run hayate")
    }

    fn run_json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let out = self.run(&full);
        assert!(
            out.status.success(),
            "hayate {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from hayate {:?}: {e}\nstdout: {}",
                args,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn write(&self, name: &str, body: &str) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, body).expect("write sandbox file");
        path
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn help_and_version_describe_the_cli() {
    let sandbox = Sandbox::new("help");
    let help = sandbox.run(&["--help"]);
    assert!(help.status.success());
    let out = text(&help);
    for command in ["doctor", "plan", "plan-audit", "up", "keys", "report"] {
        assert!(out.contains(command), "help is missing `{command}`");
    }
    let version = sandbox.run(&["--version"]);
    assert!(version.status.success());
    assert!(text(&version).contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn keys_layouts_lists_all_embedded_layouts() {
    let sandbox = Sandbox::new("layouts");
    let rows = sandbox.run_json(&["keys", "layouts"]);
    let arr = rows.as_array().expect("layouts array");
    assert_eq!(arr.len(), 34);
    for id in ["en-us", "ru", "de", "fr", "pt-br", "ja"] {
        assert!(arr.iter().any(|row| row["id"] == id), "missing layout {id}");
    }
    let ru = arr.iter().find(|row| row["id"] == "ru").unwrap();
    assert!(ru["rows"].as_u64().unwrap() > 100);
    assert_eq!(ru["non_ascii"], true);
}

#[test]
fn keys_show_and_limits_are_consistent() {
    let sandbox = Sandbox::new("show");
    let show = sandbox.run_json(&["keys", "show", "de", "--limit", "0"]);
    assert_eq!(show["layout"], "de");
    let chars = show["characters"].as_array().expect("characters");
    assert_eq!(
        show["total_characters"].as_u64().unwrap() as usize,
        chars.len()
    );
    let z = chars
        .iter()
        .find(|row| row["char"] == "z")
        .expect("z on de");
    assert_eq!(z["stroke"], "y");
    let limited = sandbox.run_json(&["keys", "show", "de", "--limit", "3"]);
    assert_eq!(limited["characters"].as_array().unwrap().len(), 3);
    let keysyms = sandbox.run_json(&["keys", "show", "ru", "--keysyms", "--limit", "5"]);
    assert_eq!(keysyms["layout"], "ru");
    assert!(!keysyms["keysyms"].as_array().unwrap().is_empty());
}

#[test]
fn keys_type_plans_and_reports_untypable_text() {
    let sandbox = Sandbox::new("type");
    let en = sandbox.run_json(&["keys", "type", "Hi!", "--layout", "en-us"]);
    assert_eq!(en["complete"], true);
    assert_eq!(en["strokes_total"], 3);
    assert_eq!(en["strokes"][0]["chord"], "shift+h");
    assert_eq!(en["strokes"][2]["chord"], "shift+1");

    let ru = sandbox.run_json(&["keys", "type", "Привет", "--layout", "ru"]);
    assert_eq!(ru["complete"], true);
    assert_eq!(ru["strokes_total"], 6);
    assert_eq!(ru["fallback_count"], 0);

    // Emoji cannot be typed on a keyboard layout: JSON still describes the
    // plan, and the exit code is 1 without `--vm`.
    let out = sandbox.run(&["--json", "keys", "type", "ok 😀", "--layout", "en-us"]);
    assert_eq!(out.status.code(), Some(1));
    let plan: Value = serde_json::from_slice(&out.stdout).expect("plan JSON");
    assert_eq!(plan["complete"], false);
    assert_eq!(plan["untypable"].as_array().unwrap().len(), 1);
}

#[test]
fn keys_send_builds_qmp_payloads_without_a_vm() {
    let sandbox = Sandbox::new("send");
    let cmds = sandbox.run_json(&["keys", "send", "ctrl+alt+delete, cmd+space"]);
    let arr = cmds.as_array().expect("QMP commands");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["execute"], "send-key");
    let keys = arr[0]["arguments"]["keys"].as_array().unwrap();
    let names: Vec<&str> = keys
        .iter()
        .map(|k| k["data"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(names, ["ctrl", "alt", "delete"]);
    let hold = arr[1]["arguments"]["hold-time"].as_u64().unwrap();
    assert!(hold > 0 && hold <= 1000);
}

#[test]
fn keys_keysym_resolves_layout_specific_characters() {
    let sandbox = Sandbox::new("keysym");
    let backspace = sandbox.run_json(&["keys", "keysym", "XK_BackSpace"]);
    assert_eq!(backspace["keysyms"][0]["chord"], "backspace");
    let ruble = sandbox.run_json(&["keys", "keysym", "U20BD", "--layout", "ru"]);
    let row = &ruble["keysyms"][0];
    assert_eq!(row["value"], 0x0100_20bd);
    assert_eq!(row["chord"], "altgr+8");
    let qcodes: Vec<&str> = row["qcodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q.as_str().unwrap_or(""))
        .collect();
    assert_eq!(qcodes, ["alt_r", "8"]);
    // A keysym that does not exist on the layout reports a failure and exit 1.
    let out = sandbox.run(&["--json", "keys", "keysym", "U20BD", "--layout", "en-us"]);
    assert_eq!(out.status.code(), Some(1));
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(payload["failures"].as_array().unwrap().len(), 1);
}

#[test]
fn keys_shortcuts_search_returns_matching_bindings() {
    let sandbox = Sandbox::new("shortcuts");
    let one = sandbox.run_json(&["keys", "shortcuts", "copy"]);
    let arr = one.as_array().expect("shortcuts");
    assert!(arr.iter().any(|s| s["id"] == "copy"));
    let all = sandbox.run_json(&["keys", "shortcuts"]);
    assert!(all.as_array().unwrap().len() >= 40);
    let tui = sandbox.run_json(&["keys", "shortcuts", "--tui"]);
    assert!(!tui.as_array().unwrap().is_empty());
}

#[test]
fn bad_layout_errors_cleanly_with_exit_code_one() {
    let sandbox = Sandbox::new("bad-layout");
    let out = sandbox.run(&["keys", "type", "hello", "--layout", "xx-nope"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("error:"), "stderr was: {err}");
    assert!(err.contains("xx-nope") || err.to_lowercase().contains("layout"));
}

#[test]
fn config_path_respects_data_dir_override() {
    let sandbox = Sandbox::new("config");
    let value = sandbox.run_json(&["config", "path"]);
    let data = Path::new(value["data"].as_str().expect("data path"));
    assert_eq!(data, sandbox.dir.join("data"));
    assert!(value["engine"].is_null() || value["engine"].is_string());
}

#[test]
fn plan_audit_reports_hints_and_diff() {
    let sandbox = Sandbox::new("audit");
    let baseline = r#"{
      "name": "macos", "profile": "hayate", "vcpus": 4, "memory_mib": 4096,
      "ssh_port": 2222, "disk_bus": "virtio", "cache": "none",
      "aio": "io_uring", "gpu": "vmware-svga", "display": "vnc",
      "mouse": "tablet", "keymap": "en-us", "audio": true,
      "argv": ["-enable-kvm", "-cpu", "Skylake-Client,avx2=on,hv-tlbflush=on",
               "-m", "4096", "-device", "virtio-balloon-pci",
               "-device", "qemu-xhci,id=xhci", "-device", "virtio-rng-pci",
               "-netdev", "user,hostfwd=tcp:127.0.0.1:2222-:22",
               "-qmp", "unix:qmp.sock,server,nowait", "-serial", "file:serial.log"]
    }"#;
    let current = r#"{
      "name": "macos", "profile": "hayate", "vcpus": 8, "memory_mib": 8192,
      "ssh_port": 2222, "disk_bus": "virtio", "cache": "unsafe",
      "aio": "threads", "gpu": "vmware-svga", "display": "vnc",
      "mouse": "tablet", "keymap": "ru", "audio": true,
      "argv": ["-enable-kvm", "-cpu", "Skylake-Client,avx2=on,hv-tlbflush=on",
               "-m", "8192", "-device", "virtio-balloon-pci",
               "-device", "qemu-xhci,id=xhci", "-device", "virtio-rng-pci",
               "-netdev", "user,hostfwd=tcp:0.0.0.0:2222-:22",
               "-qmp", "unix:qmp.sock,server,nowait", "-serial", "file:serial.log"]
    }"#;
    let old_path = sandbox.write("old.json", baseline);
    let new_path = sandbox.write("new.json", current);
    let report = sandbox.run_json(&[
        "plan-audit",
        new_path.to_str().unwrap(),
        "--diff",
        old_path.to_str().unwrap(),
    ]);
    assert_eq!(report["features"]["vcpus"], 8);
    assert_eq!(report["features"]["keymap"], "ru");
    let codes: Vec<&str> = report["hints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["code"].as_str().unwrap_or(""))
        .collect();
    assert!(codes.contains(&"cache-unsafe"));
    assert!(codes.contains(&"hostfwd-exposed"));
    assert!(codes.contains(&"hugepages"));
    let changed: Vec<&str> = report["diff"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["field"].as_str().unwrap_or(""))
        .collect();
    for field in ["vcpus", "memory_mib", "cache", "keymap", "argv"] {
        assert!(changed.contains(&field), "diff missing {field}");
    }
    let human = sandbox.run(&[
        "plan-audit",
        new_path.to_str().unwrap(),
        "--diff",
        old_path.to_str().unwrap(),
    ]);
    assert!(human.status.success());
    let out = text(&human);
    assert!(out.contains("Hints:"));
    assert!(out.contains("cache-unsafe"));
    assert!(out.contains("Diff vs"));
}

#[test]
fn help_lists_the_tui_launcher() {
    let sandbox = Sandbox::new("help-tui");
    let out = sandbox.run(&["--help"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("tui"), "help output: {text}");
    assert!(text.contains("Launch the interactive terminal dashboard"));
}
