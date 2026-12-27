//! Hayate TUI — a keyboard-driven terminal dashboard for the Hayate VM engine.
//!
//! This binary is a thin terminal event loop around the `hayate_tui` library:
//! it forwards key presses to [`App::handle_key`], calls [`App::tick`] for
//! periodic refreshes and renders [`ui::draw`] with ratatui.

use crossterm::event::{self, Event, KeyEventKind};
use hayate_tui::app::App;
use hayate_tui::ui;
use std::io::{ErrorKind, IsTerminal};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

const POLL_MS: u64 = 200;
const WATCHDOG_MS: u64 = 50;
const WATCHDOG_GRACE_MS: u64 = 250;

const USAGE: &str = "\
wsm-linux terminal dashboard for VMs, monitoring, events, logs and host shares.

Usage: hayate-tui [OPTIONS]

Options:
  -h, --help      Show this help and exit
  -V, --version   Show the version and exit

The dashboard needs an interactive terminal (stdin and stdout must be TTYs).
For scripts and pipes use the `wsm-linux` CLI instead.";

/// Set by termination signals so the event loop can exit and restore the
/// terminal instead of leaving it in raw mode.
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Signal number that requested termination (0 when none).
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);

enum CliAction {
    Run,
    Help,
    Version,
    Error(String),
}

fn parse_args(args: impl IntoIterator<Item = String>) -> CliAction {
    let mut action = CliAction::Run;
    for arg in args {
        let next = match arg.as_str() {
            "-h" | "--help" => CliAction::Help,
            "-V" | "--version" => CliAction::Version,
            other => {
                return CliAction::Error(format!("unknown argument '{other}'"));
            }
        };
        action = next;
    }
    action
}

extern "C" fn request_stop(signal: libc::c_int) {
    STOP_SIGNAL.store(signal, Ordering::SeqCst);
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

/// Install handlers for SIGINT, SIGTERM and SIGHUP. The handler only stores to
/// atomics, which is async-signal-safe.
fn install_signal_handlers() {
    // SAFETY: `request_stop` only performs atomic stores and the handler
    // pointer remains valid for the lifetime of the process.
    unsafe {
        let handler = request_stop as *const () as libc::sighandler_t;
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::signal(signal, handler);
        }
    }
}

fn main() {
    match parse_args(std::env::args().skip(1)) {
        CliAction::Help => {
            println!("{USAGE}");
            return;
        }
        CliAction::Version => {
            println!("hayate-tui {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        CliAction::Error(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            std::process::exit(2);
        }
        CliAction::Run => {}
    }
    match try_main() {
        Ok(()) => {
            if STOP_REQUESTED.load(Ordering::SeqCst) {
                let signal = STOP_SIGNAL.load(Ordering::SeqCst);
                if signal > 0 {
                    std::process::exit(128 + signal);
                }
            }
        }
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(1);
        }
    }
}

fn try_main() -> anyhow::Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!(
            "hayate-tui requires an interactive terminal; use the `wsm-linux` CLI for scripts and pipes"
        );
    }
    install_signal_handlers();
    let saved_termios = capture_termios();
    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(err) => {
            ratatui::restore();
            anyhow::bail!("failed to initialize terminal: {err}");
        }
    };
    spawn_watchdog(saved_termios);
    let result = run_app(&mut terminal);
    ratatui::restore();
    result
}

/// Snapshot the terminal attributes so an emergency exit can restore them.
fn capture_termios() -> Option<libc::termios> {
    // SAFETY: `tcgetattr` initializes the structure on success and we only
    // read it when it returned 0.
    unsafe {
        let mut termios: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut termios) == 0 {
            Some(termios)
        } else {
            None
        }
    }
}

/// True when the controlling terminal has hung up (window closed, pty gone).
fn terminal_hung_up() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll` reads/writes the single valid `pollfd` we pass.
    let rc = unsafe { libc::poll(&mut fd, 1, 0) };
    rc > 0 && (fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
}

/// Restore terminal attributes and leave the alternate screen. Safe to call
/// from the watchdog thread and only uses async-signal-safe syscalls.
fn emergency_restore(saved: Option<&libc::termios>) {
    if let Some(termios) = saved {
        // SAFETY: `termios` came from `tcgetattr` on the same descriptor.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, termios);
        }
    }
    let sequence = b"\x1b[?1049l\x1b[?25h";
    // SAFETY: writes a valid byte slice to stdout; errors are irrelevant
    // while tearing down after terminal loss.
    unsafe {
        libc::write(
            libc::STDOUT_FILENO,
            sequence.as_ptr() as *const libc::c_void,
            sequence.len(),
        );
    }
}

/// Background safety net: crossterm 0.28 can spin forever when the tty is
/// closed underneath it, and a signal can interrupt a blocking poll. The
/// watchdog notices both and restores the terminal before exiting.
fn spawn_watchdog(saved: Option<libc::termios>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(WATCHDOG_MS));
        if terminal_hung_up() {
            emergency_restore(saved.as_ref());
            // SAFETY: immediate exit; the terminal has already been restored.
            unsafe { libc::_exit(0) };
        }
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            // Give the main loop a moment to restore the terminal normally.
            std::thread::sleep(Duration::from_millis(WATCHDOG_GRACE_MS));
            emergency_restore(saved.as_ref());
            let signal = STOP_SIGNAL.load(Ordering::SeqCst);
            let code = if signal > 0 { 128 + signal } else { 0 };
            // SAFETY: immediate exit after restoring the terminal.
            unsafe { libc::_exit(code) };
        }
    });
}

fn run_app(terminal: &mut ratatui::DefaultTerminal) -> anyhow::Result<()> {
    let mut app = App::new();
    let mut redraw = true;
    loop {
        if (app.should_quit && app.busy().is_none()) || STOP_REQUESTED.load(Ordering::SeqCst) {
            break;
        }
        if let Some(mut command) = app.ssh.take() {
            terminal.show_cursor()?;
            ratatui::try_restore()?;
            let status = command.status();
            crossterm::terminal::enable_raw_mode()?;
            crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
            terminal.clear()?;
            app.refresh();
            match status {
                Ok(code) if code.success() => app.say("SSH session ended"),
                Ok(code) => app.say_error(format!("SSH ended with {code}")),
                Err(err) => app.say_error(format!("SSH failed: {err}")),
            }
            redraw = true;
        }
        if redraw {
            terminal.draw(|frame| ui::draw(frame, &app))?;
            redraw = false;
        }
        match event::poll(Duration::from_millis(POLL_MS)) {
            Ok(true) => match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press && !app.should_quit => {
                    app.handle_key(key);
                    redraw = true;
                }
                Ok(Event::Resize(..) | Event::FocusGained) => redraw = true,
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            },
            Ok(false) => {}
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err.into()),
        }
        redraw |= app.tick();
    }
    Ok(())
}
