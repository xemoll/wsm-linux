//! `hayate` — macOS on Linux at wind speed. CLI front-end for the C++ engine
//! (probe, planner, QMP, runner, bench), the Rust provisioner and the daemon.

mod autotune;
mod bundle;
mod desktop;
mod diagnostics;
mod doctor;
mod install;
mod keyscmd;
mod memcmd;
mod monitor;
mod netdiag;
mod plan_audit;
mod presets;
mod profiles;
mod report;
mod setupcmd;
mod sshcmd;
mod tune;
mod util;
mod vm;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use hayate_proto::config::Config;
use hayate_proto::{paths, VERSION};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "wsm-linux",
    version = VERSION,
    about = "Manage macOS guests on Linux/KVM",
    long_about = "wsm-linux runs macOS guests on Linux/KVM using QEMU, OpenCore and OVMF.\n\n\
The C++ engine probes the host, plans CPU pinning / hugepages / aio, supervises QEMU and\n\
talks QMP; this Rust CLI provisions assets, manages VMs, tunes the host and integrates with\n\
the guest over SSH and WebDAV."
)]
struct Cli {
    /// Path to config.toml (default: $XDG_CONFIG_HOME/hayate/config.toml)
    #[arg(long, global = true, env = "HAYATE_CONFIG", hide_env_values = true)]
    config: Option<PathBuf>,
    /// Data directory override (default: $XDG_DATA_HOME/hayate)
    #[arg(long, global = true, env = "HAYATE_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Check host readiness for macOS virtualization
    Doctor,
    /// Show the launch plan (QEMU argv, topology, affinity) for a VM
    Plan {
        #[arg(default_value = "macos")]
        name: String,
        #[command(flatten)]
        opts: PlanCli,
        /// Append optimisation/security hints from hayate-proto's plan analysis
        #[arg(long)]
        explain: bool,
    },
    /// Audit a saved plan.json for optimisation hints and compare two plans
    PlanAudit {
        /// Path to a saved plan.json
        plan: PathBuf,
        /// Compare against an older baseline plan.json
        #[arg(long)]
        diff: Option<PathBuf>,
    },
    #[command(about = "Boot a VM in the foreground (Ctrl-C terminates QEMU, not the guest OS)")]
    Up {
        name: String,
        #[command(flatten)]
        opts: PlanCli,
        /// Detach and return once QEMU has been launched
        #[arg(long)]
        detach: bool,
    },
    #[command(about = "Start a saved VM in the background (uses hayated if available)")]
    Start { name: String },
    #[command(about = "Pause guest execution without releasing its RAM")]
    Pause { name: String },
    #[command(about = "Continue a paused guest")]
    Resume { name: String },
    #[command(about = "Ask the guest OS to shut down via ACPI without forcing QEMU to exit")]
    Shutdown { name: String },
    #[command(about = "Terminate QEMU; unsaved work may be lost. Prefer shutdown first")]
    Stop {
        name: String,
        /// Seconds to wait before forcing SIGKILL
        #[arg(long, default_value_t = 15)]
        timeout: u64,
    },
    /// Show VM state, process metrics and optionally live QMP status
    Status {
        name: Option<String>,
        /// Query QEMU over QMP for live status
        #[arg(long)]
        qmp: bool,
    },
    /// List VMs known to Hayate
    List,
    /// Show VM logs (serial console, QEMU stderr, runner events)
    Logs {
        name: String,
        /// serial, qemu, runner or events
        #[arg(long, default_value = "serial")]
        kind: String,
        #[arg(long, short = 'n', default_value_t = 50)]
        lines: usize,
        #[arg(long, short)]
        follow: bool,
    },
    /// Manage qcow2 disks
    Disk {
        #[command(subcommand)]
        cmd: DiskCmd,
    },
    /// Provision assets: recovery image, OpenCore, OVMF
    Setup {
        #[command(subcommand)]
        cmd: SetupCmd,
    },
    /// Check or apply host tuning (KVM ignore_msrs, hugepages)
    Tune {
        /// Apply settings (requires root; run with sudo)
        #[arg(long)]
        apply: bool,
        /// Allocate a 2 MiB hugepage pool of this many MiB (requires --apply)
        #[arg(long)]
        hugepages: Option<u64>,
    },
    /// Serve a host folder to the guest over WebDAV (mount from macOS Finder)
    Share {
        root: Option<PathBuf>,
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        read_only: bool,
        /// Optional HTTP Basic auth user
        #[arg(long, requires = "password")]
        user: Option<String>,
        #[arg(long, requires = "user")]
        password: Option<String>,
    },
    /// Open an SSH session (or run a command) in the guest
    Ssh {
        name: String,
        #[arg(last = true)]
        command: Vec<String>,
    },
    #[command(about = "List guest apps and system utilities, optionally matching a name")]
    Apps {
        name: String,
        #[arg(long)]
        search: Option<String>,
        #[arg(
            long,
            help = "Only list applications in /Applications and ~/Applications"
        )]
        user_only: bool,
    },
    /// Open an application in the guest (macOS `open -a`)
    Open {
        name: String,
        #[arg(long, help = "Start or resume the saved VM, then wait for SSH")]
        start: bool,
        #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=1800), requires = "start", help = "Maximum seconds to wait for Remote Login after starting the VM")]
        wait: u64,
        #[arg(long, help = "Open the VNC desktop (incompatible with --json)")]
        view: bool,
        #[arg(required = true, num_args = 1..)]
        app: Vec<String>,
    },
    /// Read or write the guest clipboard
    Clipboard {
        name: String,
        #[arg(value_enum)]
        action: ClipboardAction,
        text: Option<String>,
    },
    /// Capture the guest screen to a PNG file
    Screenshot {
        name: String,
        #[arg(short, long, default_value = "screenshot.png")]
        out: PathBuf,
    },
    /// Run engine micro-benchmarks
    Bench {
        #[arg(long)]
        iterations: Option<u32>,
    },
    /// Show effective configuration and paths, or create config.toml
    Config {
        #[command(subcommand)]
        cmd: Option<ConfigCmd>,
    },
    /// Inspect host memory compression (KSM, zram, zswap, THP, hugepages) and process RSS
    Memory {
        /// Optional PID to inspect in detail
        #[arg(long)]
        pid: Option<u32>,
        /// Optional VM name (resolves PID from vm-state.json)
        #[arg(long, conflicts_with = "pid")]
        vm: Option<String>,
    },
    /// Send live QMP control commands to a running VM
    Qmp {
        name: String,
        #[arg(long, default_value_t = 3000)]
        timeout: u64,
        #[command(subcommand)]
        cmd: QmpCmd,
    },
    /// Manage qcow2 snapshots for a VM disk
    Snapshot {
        name: String,
        #[command(subcommand)]
        cmd: SnapshotCmd,
    },
    /// Analyze host CPU topology, governor, jitter score and scheduling split
    Latency,
    /// Generate or apply an optimal config.toml tuned for this host
    Optimize {
        /// Target profile: kaze (balanced), hayate (fast, host headroom), shizuku (low RAM)
        #[arg(long, default_value = "hayate")]
        profile: String,
        /// Write the optimized config to config.toml (backs up existing file to .toml.bak)
        #[arg(long)]
        apply: bool,
    },
    /// Export macOS apps as Linux XDG .desktop launchers (WSM-style integration)
    Desktop {
        #[command(subcommand)]
        cmd: DesktopCmd,
    },
    #[command(about = "Open the VM's VNC display in an installed viewer")]
    View {
        name: String,
        #[arg(long, help = "Start or resume the VM using its saved plan")]
        start: bool,
        #[command(flatten)]
        viewer: ViewerCli,
    },
    /// Deep host & live VM bottleneck diagnostics (CPU/SMT/hugepages/VPN)
    Diag {
        /// Optional running VM name to audit thread/SMT contention
        vm: Option<String>,
    },
    /// Continuously rebalance dynamic QEMU housekeeping/IO threads away from vCPU cores
    Autotune {
        name: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value_t = 1)]
        passes: u32,
        #[arg(long, default_value_t = 2000)]
        interval_ms: u64,
    },
    /// Hardware-tuned VM configuration presets (gaming-host, dev-balanced, max-throughput, etc.)
    Preset {
        #[command(subcommand)]
        cmd: PresetCmd,
    },
    /// Track macOS Recovery installation progress and post-install checklist
    Install {
        #[command(subcommand)]
        cmd: InstallCmd,
    },
    /// Inspect local service ports (:2222/:5900/:8080/:8088) and VPN/tunnel routing
    Netdiag,
    /// Generate a Markdown or JSON host & VM health report
    Report {
        vm: Option<String>,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Watch live VM CPU, disk growth, write speed, and RSS with sparklines
    Watch {
        name: String,
        #[arg(long, default_value_t = 5)]
        samples: u32,
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
        /// Emit CSV rows instead of sparklines
        #[arg(long)]
        csv: bool,
    },
    /// Dedicated streaming program/file transfer server (guest reaches http://10.0.2.2:<port>/)
    Transfer {
        #[command(subcommand)]
        cmd: TransferCmd,
    },
    /// Launch the interactive terminal dashboard (hayate-tui)
    Tui,
    /// Keyboard layouts, text typing, key injection and shortcut reference
    Keys {
        #[command(subcommand)]
        cmd: keyscmd::KeysCmd,
    },
}

const DEFAULT_VIEW_SIZE: &str = "1920x1080";

#[derive(Args, Debug)]
struct ViewerCli {
    #[arg(
        long,
        help = "Target Hyprland monitor (e.g. DP-1) without stealing focus"
    )]
    monitor: Option<String>,
    #[arg(
        long,
        requires = "monitor",
        help = "Open silently on this Hyprland workspace"
    )]
    workspace: Option<String>,
    #[arg(long, default_value = DEFAULT_VIEW_SIZE, help = "Viewer window and requested VNC desktop size")]
    size: String,
    #[arg(long, help = "Start the viewer in fullscreen mode")]
    fullscreen: bool,
}

#[derive(Subcommand, Debug)]
enum InstallCmd {
    #[command(about = "Estimate disk image growth, not actual installer progress")]
    Status {
        name: String,
        #[arg(long, default_value = "sonoma")]
        release: String,
        #[arg(long, default_value_t = 3)]
        sample_s: u64,
    },
    /// Show the post-install readiness checklist
    Guide { name: String },
}

#[derive(Subcommand, Debug)]
enum PresetCmd {
    List,
    Show { id: String },
    Apply { id: String },
}

#[derive(Subcommand, Debug)]
enum TransferCmd {
    /// Start the dedicated streaming transfer server (default port 8088)
    Serve {
        /// Host folder for transferred programs/files (default: <data>/transfer)
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        /// Optional HTTP Basic auth user
        #[arg(long, requires = "password")]
        user: Option<String>,
        #[arg(long, requires = "user")]
        password: Option<String>,
    },
    /// List files received in the transfer folder
    List {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    #[command(about = "Copy a file over SSH to the guest's Downloads folder without overwriting")]
    Push {
        name: String,
        file: PathBuf,
        #[arg(long, help = "Open the transferred .dmg, .pkg or .app.zip in macOS")]
        open: bool,
    },
    /// Pull an installed .app from /Applications or ~/Applications inside a running macOS VM over SSH
    Pull {
        /// VM name
        name: String,
        /// Application name inside /Applications (e.g. Safari or "Visual Studio Code")
        app: String,
        /// Output directory on host (default: <data>/transfer)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Also export a Linux XDG .desktop launcher for the app
        #[arg(long)]
        desktop: bool,
        /// Also unpack the pulled .app.zip into the output directory
        #[arg(long)]
        extract: bool,
    },
    /// Pull all user-installed .app bundles from /Applications and ~/Applications over SSH
    PullAll {
        /// VM name
        name: String,
        /// Output directory on host (default: <data>/transfer)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Also export Linux XDG .desktop launchers for every pulled app
        #[arg(long)]
        desktop: bool,
        /// Also unpack every pulled .app.zip into the output directory
        #[arg(long)]
        extract: bool,
    },
    /// Show transfer directory stats and macOS push/pull commands
    Info {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        port: Option<u16>,
    },
    /// Write or verify a SHA-256 manifest.json for transferred apps/files
    Verify {
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Write/refresh manifest.json instead of verifying
        #[arg(long)]
        write: bool,
    },
    /// Remove stale aborted .part-* upload temp files
    Cleanup {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long, default_value_t = 3600)]
        max_age_s: u64,
    },
}

#[derive(Subcommand, Debug)]
enum DesktopCmd {
    /// Export apps from a VM (or explicit --app names) into ~/.local/share/applications
    Export {
        name: String,
        /// Explicit app name(s); omit to query /Applications on the VM over SSH
        #[arg(long)]
        app: Vec<String>,
    },
    /// List Hayate-managed .desktop launchers
    List,
    /// Remove Hayate-managed .desktop launchers (never touches foreign entries)
    Clean {
        #[arg(long)]
        vm: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum QmpCmd {
    Status,
    Pause,
    Resume,
    Powerdown,
    Reset,
    Balloon {
        /// Optional target memory in MiB (omit to query current balloon size)
        #[arg(long)]
        mib: Option<u64>,
    },
    Block,
    Cpus,
    Screendump {
        #[arg(long)]
        out: PathBuf,
    },
    Key {
        /// Comma-separated QEMU keycodes (e.g. ctrl,alt,delete or ret)
        #[arg(long)]
        keys: String,
    },
    Hmp {
        #[arg(long)]
        command: String,
    },
    Raw {
        #[arg(
            value_name = "JSON",
            help = r#"QMP request, for example '{"execute":"query-vnc"}'"#
        )]
        request: String,
    },
}

#[derive(Subcommand, Debug)]
enum SnapshotCmd {
    List,
    Create { tag: String },
    Restore { tag: String },
    Delete { tag: String },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum ClipboardAction {
    Get,
    Set,
    /// Copy macOS clipboard into host Wayland clipboard (wl-copy)
    Pull,
    /// Copy host Wayland clipboard (wl-paste) into macOS clipboard
    Push,
}

#[derive(Subcommand, Debug)]
enum DiskCmd {
    /// Create a qcow2 disk at <data>/vms/<name>/disk.qcow2
    Create {
        name: String,
        #[arg(long, default_value = "64G")]
        size: String,
        #[arg(long)]
        force: bool,
    },
    /// Grow a qcow2 disk
    Resize {
        name: String,
        #[arg(long)]
        size: String,
    },
    /// Show qemu-img info for a VM disk
    Info { name: String },
    /// Reclaim unused space and compress a qcow2 disk (zstd by default)
    Compact {
        name: String,
        /// Compression algorithm: zstd (faster, smaller) or zlib (legacy compatible)
        #[arg(long, default_value = "zstd")]
        compression: String,
    },
}

#[derive(Subcommand, Debug)]
enum SetupCmd {
    /// Download a macOS recovery image (Apple osrecovery), verify it, convert to BaseSystem.img
    Recovery {
        /// Product: high-sierra, mojave, catalina, big-sur, monterey, ventura, sonoma, sequoia, tahoe
        #[arg(long, default_value = "sonoma")]
        product: String,
        #[arg(long)]
        out: Option<PathBuf>,
        /// Keep the .dmg only; do not run dmg2img
        #[arg(long)]
        no_convert: bool,
        /// Re-download even if a verified image is cached
        #[arg(long)]
        force: bool,
    },
    /// Verify a local recovery DMG against its signed chunklist, without network access
    Verify {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Fetch OpenCore.qcow2 (pinned OSX-KVM release) or build one from an EFI folder
    Opencore {
        #[arg(long, conflicts_with_all = ["from_efi", "from_url"])]
        from_file: Option<PathBuf>,
        #[arg(long, conflicts_with_all = ["from_file", "from_url"])]
        from_efi: Option<PathBuf>,
        #[arg(long, conflicts_with_all = ["from_file", "from_efi"])]
        from_url: Option<String>,
        /// Do not ensure OVMF firmware is present
        #[arg(long)]
        skip_ovmf: bool,
        #[arg(long)]
        force: bool,
    },
    /// Fetch pinned OVMF firmware (or detect a system edk2-ovmf install)
    Ovmf {
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ConfigCmd {
    Show,
    Path,
    Init {
        #[arg(long)]
        force: bool,
    },
}

/// VM plan options shared by `plan` and `up`; unset values come from config.toml.
#[derive(Args, Debug, Clone, Default)]
pub struct PlanCli {
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long)]
    pub cpus: Option<i64>,
    #[arg(long)]
    pub memory: Option<i64>,
    #[arg(long)]
    pub install: bool,
    #[arg(long)]
    pub disk: Option<PathBuf>,
    #[arg(long)]
    pub opencore: Option<PathBuf>,
    #[arg(long)]
    pub ovmf_code: Option<PathBuf>,
    #[arg(long)]
    pub ovmf_vars: Option<PathBuf>,
    #[arg(long)]
    pub base_system: Option<PathBuf>,
    #[arg(long)]
    pub qemu_bin: Option<String>,
    #[arg(long)]
    pub gpu: Option<String>,
    /// Display resolution WxH (e.g. 1920x1080; applied via VGA EDID/xres/yres when --gpu std)
    #[arg(long)]
    pub resolution: Option<String>,
    #[arg(long)]
    pub vnc: Option<String>,
    #[arg(long)]
    pub ssh_port: Option<u16>,
    #[arg(long, conflicts_with = "audio_off")]
    pub audio_on: bool,
    #[arg(long, conflicts_with = "audio_on")]
    pub audio_off: bool,
    /// Host audio backend: auto, pipewire, pa, alsa, none
    #[arg(long)]
    pub audio_backend: Option<String>,
    /// Guest audio device: usb-audio (native speaker+mic), hda, both
    #[arg(long)]
    pub audio_device: Option<String>,
    /// Display backend: vnc, gtk, sdl
    #[arg(long)]
    pub display: Option<String>,
    /// Keyboard layout passed to QEMU (-k), e.g. en-us or ru
    #[arg(long)]
    pub keymap: Option<String>,
    /// Pointer mode: tablet, mouse, both
    #[arg(long)]
    pub mouse: Option<String>,
    #[arg(long, conflicts_with = "no_hugepages")]
    pub hugepages: bool,
    #[arg(long, conflicts_with = "hugepages")]
    pub no_hugepages: bool,
    #[arg(long)]
    pub cache: Option<String>,
    #[arg(long)]
    pub aio: Option<String>,
    #[arg(long)]
    pub disk_bus: Option<String>,
    #[arg(long)]
    pub cpu_model: Option<String>,
    #[arg(long)]
    pub osk: Option<String>,
    #[arg(long = "extra-arg", value_name = "ARG")]
    pub extra_arg: Vec<String>,
}

pub struct Ctx {
    pub json: bool,
    pub config_path: Option<PathBuf>,
}

fn main() {
    let cli = Cli::parse();
    if matches!(
        cli.cmd,
        Cmd::Setup { .. }
            | Cmd::Disk {
                cmd: DiskCmd::Compact { .. }
            }
    ) {
        unsafe {
            libc::nice(5);
        }
    }
    if cli.json && matches!(cli.cmd, Cmd::Open { view: true, .. }) {
        Cli::command()
            .error(
                clap::error::ErrorKind::ArgumentConflict,
                "'open --view' cannot be used with '--json'",
            )
            .exit();
    }
    if !matches!(
        cli.cmd,
        Cmd::Clipboard {
            action: ClipboardAction::Set | ClipboardAction::Push | ClipboardAction::Pull,
            ..
        } | Cmd::Setup { .. }
    ) {
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    if let Some(d) = &cli.data_dir {
        std::env::set_var("HAYATE_DATA_DIR", d);
    }
    if let Some(c) = &cli.config {
        std::env::set_var("HAYATE_CONFIG", c);
    }
    let ctx = Ctx {
        json: cli.json,
        config_path: cli.config.clone(),
    };
    let res = dispatch(&cli, &ctx);
    match res {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            if matches!(cli.cmd, Cmd::Open { view: true, .. }) {
                let reason = e.to_string();
                let _ = std::process::Command::new("notify-send")
                    .args([
                        "--",
                        "wsm-linux",
                        reason.lines().next().unwrap_or("Cannot open application"),
                    ])
                    .env_remove("WSM_OSK")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
            }
            std::process::exit(1);
        }
    }
}

#[test]
fn raw_qmp_payload_is_independent_of_json_output() {
    let payload = r#"{"execute":"query-vnc"}"#;
    for args in [
        vec!["qmp", "demo", "raw", "--json", payload],
        vec!["--json", "qmp", "demo", "raw", payload],
        vec!["qmp", "demo", "raw", payload],
    ] {
        let cli =
            Cli::try_parse_from(std::iter::once("wsm-linux").chain(args.iter().copied())).unwrap();
        assert_eq!(cli.json, args.contains(&"--json"));
        assert!(
            matches!(cli.cmd, Cmd::Qmp { cmd: QmpCmd::Raw { request }, .. } if request == payload)
        );
    }
}

fn dispatch(cli: &Cli, ctx: &Ctx) -> Result<i32> {
    match &cli.cmd {
        Cmd::Doctor => doctor::run(ctx),
        Cmd::Plan {
            name,
            opts,
            explain,
        } => {
            let cfg = load_config(ctx)?;
            vm::cmd_plan(ctx, name, opts, &cfg, *explain)
        }
        Cmd::PlanAudit { plan, diff } => plan_audit::cmd_plan_audit(ctx, plan, diff.as_deref()),
        Cmd::Up { name, opts, detach } => {
            if let Some(value) = &opts.osk {
                std::env::set_var("WSM_OSK", value);
            }
            let cfg = load_config(ctx)?;
            vm::cmd_up(ctx, name, opts, &cfg, *detach)
        }
        Cmd::Start { name } => vm::cmd_start(ctx, name),
        Cmd::Pause { name } => memcmd::cmd_qmp(ctx, name, 3000, &QmpCmd::Pause),
        Cmd::Resume { name } => memcmd::cmd_qmp(ctx, name, 3000, &QmpCmd::Resume),
        Cmd::Shutdown { name } => memcmd::cmd_qmp(ctx, name, 3000, &QmpCmd::Powerdown),
        Cmd::Stop { name, timeout } => vm::cmd_stop(ctx, name, *timeout),
        Cmd::Status { name, qmp } => vm::cmd_status(ctx, name.as_deref(), *qmp),
        Cmd::List => vm::cmd_list(ctx),
        Cmd::Logs {
            name,
            kind,
            lines,
            follow,
        } => vm::cmd_logs(ctx, name, kind, *lines, *follow),
        Cmd::Disk { cmd } => vm::cmd_disk(ctx, cmd),
        Cmd::Setup { cmd } => setupcmd::run(ctx, cmd),
        Cmd::Tune { apply, hugepages } => tune::run(ctx, *apply, *hugepages),
        Cmd::Share {
            root,
            bind,
            port,
            read_only,
            user,
            password,
        } => {
            let cfg = load_config(ctx)?;
            cmd_share(
                ctx,
                &cfg,
                root.clone(),
                bind.clone(),
                *port,
                *read_only,
                user.clone(),
                password.clone(),
            )
        }
        Cmd::Ssh { name, command } => {
            let cfg = load_config(ctx)?;
            sshcmd::cmd_ssh(ctx, &cfg, name, command)
        }
        Cmd::Apps {
            name,
            search,
            user_only,
        } => {
            let cfg = load_config(ctx)?;
            sshcmd::cmd_apps(ctx, &cfg, name, *user_only, search.as_deref())
        }
        Cmd::Open {
            name,
            app,
            start,
            wait,
            view,
        } => {
            let cfg = load_config(ctx)?;
            sshcmd::cmd_open(ctx, &cfg, name, app, start.then_some(*wait), *view)
        }
        Cmd::Clipboard { name, action, text } => {
            let cfg = load_config(ctx)?;
            sshcmd::cmd_clipboard(ctx, &cfg, name, *action, text.as_deref())
        }
        Cmd::Screenshot { name, out } => {
            let cfg = load_config(ctx)?;
            sshcmd::cmd_screenshot(ctx, &cfg, name, out)
        }
        Cmd::Bench { iterations } => cmd_bench(ctx, *iterations),
        Cmd::Config { cmd } => cmd_config(ctx, cmd.as_ref()),
        Cmd::Memory { pid, vm } => memcmd::cmd_memory(ctx, *pid, vm.as_deref()),
        Cmd::Qmp { name, timeout, cmd } => memcmd::cmd_qmp(ctx, name, *timeout, cmd),
        Cmd::Snapshot { name, cmd } => memcmd::cmd_snapshot(ctx, name, cmd),
        Cmd::Latency => profiles::cmd_latency(ctx),
        Cmd::Optimize { profile, apply } => profiles::cmd_optimize(ctx, profile, *apply),
        Cmd::Desktop { cmd } => {
            let cfg = load_config(ctx)?;
            desktop::run(ctx, &cfg, cmd)
        }
        Cmd::View {
            name,
            start,
            viewer,
        } => memcmd::cmd_view(ctx, name, *start, Some(viewer)),
        Cmd::Diag { vm } => diagnostics::cmd_diag(ctx, vm.as_deref()),
        Cmd::Autotune {
            name,
            dry_run,
            passes,
            interval_ms,
        } => autotune::cmd_autotune(ctx, name, *dry_run, *passes, *interval_ms),
        Cmd::Preset { cmd } => match cmd {
            PresetCmd::List => presets::cmd_list(ctx),
            PresetCmd::Show { id } => presets::cmd_show(ctx, id),
            PresetCmd::Apply { id } => presets::cmd_apply(ctx, id),
        },
        Cmd::Install { cmd } => match cmd {
            InstallCmd::Status {
                name,
                release,
                sample_s,
            } => install::cmd_status(ctx, name, release, *sample_s),
            InstallCmd::Guide { name } => {
                let cfg = load_config(ctx)?;
                install::cmd_guide(ctx, &cfg, name)
            }
        },
        Cmd::Netdiag => {
            let cfg = load_config(ctx)?;
            netdiag::cmd_netdiag(ctx, &cfg)
        }
        Cmd::Report { vm, out } => {
            let cfg = load_config(ctx)?;
            report::cmd_report(ctx, &cfg, vm.as_deref(), out.as_deref())
        }
        Cmd::Watch {
            name,
            samples,
            interval_ms,
            csv,
        } => monitor::cmd_watch(ctx, name, *samples, *interval_ms, *csv),
        Cmd::Transfer { cmd } => {
            let cfg = load_config(ctx)?;
            bundle::cmd_transfer(ctx, &cfg, cmd)
        }
        Cmd::Tui => launch_tui(),
        Cmd::Keys { cmd } => keyscmd::run(ctx, cmd),
    }
}

/// Replace the CLI process with `hayate-tui`, preferring the binary installed
/// next to `hayate` and falling back to `PATH`.
fn launch_tui() -> Result<i32> {
    use std::os::unix::process::CommandExt;

    let mut command = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("hayate-tui")))
        .filter(|path| path.is_file())
        .map(std::process::Command::new)
        .unwrap_or_else(|| std::process::Command::new("hayate-tui"));
    let error = command.exec();
    Err(anyhow!(
        "failed to launch hayate-tui (install it alongside wsm-linux or in PATH): {error}"
    ))
}

pub fn load_config(ctx: &Ctx) -> Result<Config> {
    let cfg = Config::load(ctx.config_path.as_deref())
        .map_err(|e| anyhow!("cannot load configuration: {e}"))?;
    if let Err(errs) = cfg.validate() {
        bail!("invalid configuration:\n  - {}", errs.join("\n  - "));
    }
    Ok(cfg)
}

#[allow(clippy::too_many_arguments)]
fn cmd_share(
    ctx: &Ctx,
    cfg: &Config,
    root: Option<PathBuf>,
    bind: Option<String>,
    port: Option<u16>,
    read_only: bool,
    user: Option<String>,
    password: Option<String>,
) -> Result<i32> {
    let root = root.unwrap_or_else(|| {
        if cfg.share.root.is_empty() {
            paths::data_dir().join("share")
        } else {
            PathBuf::from(&cfg.share.root)
        }
    });
    std::fs::create_dir_all(&root).with_context(|| format!("cannot create {}", root.display()))?;
    let share = hayate_share::ShareConfig {
        root,
        bind: bind.unwrap_or_else(|| cfg.share.bind.clone()),
        port: port.unwrap_or(cfg.share.port),
        read_only: read_only || cfg.share.read_only,
        user,
        password,
    };
    let url = format!(
        "http://{}:{}/",
        if share.bind == "0.0.0.0" || share.bind == "::" {
            "127.0.0.1"
        } else {
            &share.bind
        },
        share.port
    );
    if ctx.json {
        let v = serde_json::json!({
            "root": share.root,
            "bind": share.bind,
            "port": share.port,
            "read_only": share.read_only,
            "auth": share.user.is_some(),
            "url": url,
            "guest_url": format!("http://10.0.2.2:{}/", share.port),
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("wsm-linux share  root={}", share.root.display());
        println!("  host   {url}");
        println!(
            "  guest  http://10.0.2.2:{}/  (mount from macOS Finder via Go > Connect to Server)",
            share.port
        );
        if share.read_only {
            println!("  mode   read-only");
        }
        if share.user.is_some() {
            println!("  auth   HTTP Basic");
        }
    }
    hayate_share::serve_blocking(share)?;
    Ok(0)
}

fn cmd_bench(ctx: &Ctx, iterations: Option<u32>) -> Result<i32> {
    let v = hayate_proto::engine::bench(iterations)?;
    if ctx.json {
        util::print_json(&v)?;
        return Ok(0);
    }
    let ops = ["probe", "plan", "plan_to_json", "json_parse", "argv_copy"];
    println!(
        "hayate-engine bench  iterations={}  probe_iterations={}  argv_len={}  cores={}",
        v["iterations"], v["probe_iterations"], v["argv_len"], v["host_cores"]
    );
    println!(
        "{:<13} {:>10} {:>10} {:>10} {:>10} {:>10}",
        "operation", "min µs", "median", "mean", "p95", "max"
    );
    for op in ops {
        let s = &v[op];
        if s.is_null() {
            continue;
        }
        let f = |k: &str| s[k].as_f64().unwrap_or(0.0);
        println!(
            "{:<13} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>10.1}",
            op,
            f("min_us"),
            f("median_us"),
            f("mean_us"),
            f("p95_us"),
            f("max_us")
        );
    }
    Ok(0)
}

fn cmd_config(ctx: &Ctx, cmd: Option<&ConfigCmd>) -> Result<i32> {
    match cmd.unwrap_or(&ConfigCmd::Show) {
        ConfigCmd::Path => {
            let engine = paths::engine_bin();
            if ctx.json {
                util::print_json(&serde_json::json!({
                    "config": paths::config_path(),
                    "data": paths::data_dir(),
                    "assets": paths::assets_dir(),
                    "vms": paths::vms_dir(),
                    "runtime": paths::runtime_dir(),
                    "daemon_socket": paths::daemon_socket(),
                    "engine": engine,
                }))?;
            } else {
                println!("config        {}", paths::config_path().display());
                println!("data          {}", paths::data_dir().display());
                println!("assets        {}", paths::assets_dir().display());
                println!("vms           {}", paths::vms_dir().display());
                println!("runtime       {}", paths::runtime_dir().display());
                println!("daemon socket {}", paths::daemon_socket().display());
                println!(
                    "engine        {}",
                    engine
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "not found (build engine/ or set HAYATE_ENGINE)".into())
                );
            }
            Ok(0)
        }
        ConfigCmd::Init { force } => {
            let path = ctx.config_path.clone().unwrap_or_else(paths::config_path);
            if path.exists() && !*force {
                bail!(
                    "config already exists: {} (use --force to overwrite)",
                    path.display()
                );
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("cannot create {}", parent.display()))?;
            }
            util::publish_file(&path, *force, |tmp| {
                Ok(std::fs::write(tmp, Config::template())?)
            })
            .with_context(|| format!("cannot write {}", path.display()))?;
            if ctx.json {
                util::print_json(&serde_json::json!({"written": path}))?;
            } else {
                println!("wrote {}", path.display());
            }
            Ok(0)
        }
        ConfigCmd::Show => {
            let cfg = load_config(ctx)?;
            if ctx.json {
                util::print_json(&serde_json::to_value(&cfg)?)?;
            } else {
                print!("{}", cfg.to_toml());
            }
            Ok(0)
        }
    }
}
