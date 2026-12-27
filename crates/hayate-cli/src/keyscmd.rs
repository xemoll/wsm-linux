//! `wsm-linux keys` — keyboard layouts, typing, key injection and shortcuts.
//!
//! Bridges the embedded layout database (`hayate-input`) with QMP: text and
//! chords are translated into exact physical key sequences for the guest and
//! can be injected into a running VM.

use anyhow::{anyhow, bail, Result};
use hayate_input::chord::{KeyChord, KeySequence};
use hayate_input::keymap::LayoutDb;
use hayate_input::shortcuts::{self, MACOS_SHORTCUTS, TUI_KEYS};
use hayate_input::type_text::plan_text;
use hayate_input::vnc;
use hayate_input::{keysym, qmp, KeyError, TypePlan};
use hayate_proto::{engine, paths, validate_vm_name};
use serde_json::{json, Value};
use std::path::PathBuf;

use super::{load_config, Ctx};

#[derive(clap::Subcommand, Debug)]
pub enum KeysCmd {
    /// List embedded keyboard layouts with their character coverage
    Layouts,
    /// Show a layout's printable characters and (optionally) its keysym table
    Show {
        /// Layout id or alias (en-us, ru, de, fr, ...)
        layout: String,
        /// List keysym -> key stroke mappings instead of characters
        #[arg(long)]
        keysyms: bool,
        /// Maximum number of rows to print (0 = all)
        #[arg(long, default_value_t = 64)]
        limit: usize,
    },
    /// Detect the host keyboard layout from locale and system config
    Detect,
    /// Translate text to physical keys for a layout; inject into a VM with --vm
    Type {
        /// Text to type
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// Guest keyboard layout (default: config keymap, then locale detection)
        #[arg(long)]
        layout: Option<String>,
        /// Key hold time in milliseconds per character
        #[arg(long)]
        hold_ms: Option<u64>,
        /// Running VM name to inject the keystrokes into (omit for dry run)
        #[arg(long)]
        vm: Option<String>,
        /// QMP timeout in milliseconds
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// Parse chords (ctrl+alt+delete, cmd+space) and inject them per chord
    Send {
        /// Chord or sequence: `ctrl+c`, `cmd+space, shift+3`
        #[arg(allow_hyphen_values = true)]
        sequence: String,
        /// Running VM name to inject into (omit for dry run)
        #[arg(long)]
        vm: Option<String>,
        /// Key hold time in milliseconds per chord
        #[arg(long)]
        hold_ms: Option<u64>,
        /// QMP timeout in milliseconds
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// Translate VNC/X11 keysyms to key chords for a layout
    Keysym {
        /// Keysym names or numbers: Return, XK_BackSpace, exclam, U20BD, Cyrillic_pe, 0xff0d
        #[arg(required = true)]
        keysyms: Vec<String>,
        /// Guest keyboard layout
        #[arg(long)]
        layout: Option<String>,
        /// Running VM name to inject into (omit for dry run)
        #[arg(long)]
        vm: Option<String>,
        /// Key hold time in milliseconds per keysym
        #[arg(long)]
        hold_ms: Option<u64>,
        /// QMP timeout in milliseconds
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// List macOS guest shortcuts or the Hayate TUI key reference
    Shortcuts {
        /// Filter by id, title, category, note or keys
        query: Option<String>,
        /// Show the TUI keyboard reference instead of macOS shortcuts
        #[arg(long)]
        tui: bool,
    },
}

pub fn run(ctx: &Ctx, cmd: &KeysCmd) -> Result<i32> {
    match cmd {
        KeysCmd::Layouts => cmd_layouts(ctx),
        KeysCmd::Show {
            layout,
            keysyms,
            limit,
        } => cmd_show(ctx, layout, *keysyms, *limit),
        KeysCmd::Detect => cmd_detect(ctx),
        KeysCmd::Type {
            text,
            layout,
            hold_ms,
            vm,
            timeout_ms,
        } => cmd_type(
            ctx,
            text,
            layout.as_deref(),
            *hold_ms,
            vm.as_deref(),
            *timeout_ms,
        ),
        KeysCmd::Send {
            sequence,
            vm,
            hold_ms,
            timeout_ms,
        } => cmd_send(ctx, sequence, vm.as_deref(), *hold_ms, *timeout_ms),
        KeysCmd::Keysym {
            keysyms,
            layout,
            vm,
            hold_ms,
            timeout_ms,
        } => cmd_keysym(
            ctx,
            keysyms,
            layout.as_deref(),
            vm.as_deref(),
            *hold_ms,
            *timeout_ms,
        ),
        KeysCmd::Shortcuts { query, tui } => cmd_shortcuts(ctx, query.as_deref(), *tui),
    }
}

/// Resolve the layout for a command: explicit flag, then config `keymap`,
/// then locale detection, then `en-us`.
fn resolve_layout(explicit: Option<&str>, config_layout: Option<&str>) -> Result<&'static str> {
    if let Some(l) = explicit {
        return hayate_input::validate_layout(l).map_err(|e| anyhow!(e));
    }
    if let Some(l) = config_layout {
        if !l.trim().is_empty() {
            if let Some(id) = hayate_input::keymap::resolve_layout_id(l) {
                return Ok(id);
            }
        }
    }
    Ok(hayate_input::detect_layout().unwrap_or("en-us"))
}

fn config_layout(ctx: &Ctx) -> Option<String> {
    load_config(ctx).ok().map(|c| c.keymap)
}

fn cmd_layouts(ctx: &Ctx) -> Result<i32> {
    let db = LayoutDb::global();
    let mut rows: Vec<Value> = Vec::new();
    if ctx.json {
        for (id, title) in db.catalog() {
            let km = db.require(id).map_err(|e| anyhow!(e))?;
            rows.push(json!({
                "id": id,
                "title": title,
                "rows": km.row_count(),
                "characters": km.characters().len(),
                "non_ascii": km.has_non_ascii(),
            }));
        }
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }
    println!(
        "{:<8} {:<26} {:>5} {:>5}  SCRIPT",
        "ID", "TITLE", "ROWS", "CHARS"
    );
    for (id, title) in db.catalog() {
        let km = db.require(id).map_err(|e| anyhow!(e))?;
        println!(
            "{:<8} {:<26} {:>5} {:>5}  {}",
            id,
            title,
            km.row_count(),
            km.characters().len(),
            if km.has_non_ascii() {
                "extended"
            } else {
                "latin"
            }
        );
    }
    println!(
        "\n{} layouts embedded ({} total keymap rows). Use `wsm-linux keys show <id>` for details.",
        db.len(),
        db.ids()
            .iter()
            .filter_map(|id| db.get(id))
            .map(|k| k.row_count())
            .sum::<usize>()
    );
    Ok(0)
}

fn cmd_show(ctx: &Ctx, layout: &str, keysyms: bool, limit: usize) -> Result<i32> {
    let db = LayoutDb::global();
    let km = db.require(layout).map_err(|e| anyhow!(e))?;
    if keysyms {
        let all = km.keysyms();
        let take = if limit == 0 {
            all.len()
        } else {
            limit.min(all.len())
        };
        if ctx.json {
            let rows: Vec<Value> = all
                .iter()
                .take(take)
                .map(|(ks, stroke)| {
                    json!({
                        "keysym": keysym::name_of(*ks),
                        "value": ks,
                        "stroke": stroke.to_string(),
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "layout": km.id(),
                    "title": km.title(),
                    "total": all.len(),
                    "keysyms": rows,
                }))?
            );
        } else {
            println!("{} ({}) — {} keysyms", km.id(), km.title(), all.len());
            for (ks, stroke) in all.iter().take(take) {
                println!("  {:<24} 0x{:04x} -> {}", keysym::name_of(*ks), ks, stroke);
            }
            if take < all.len() {
                println!("  ... {} more (use --limit 0 for all)", all.len() - take);
            }
        }
        return Ok(0);
    }
    let chars = km.characters();
    let take = if limit == 0 {
        chars.len()
    } else {
        limit.min(chars.len())
    };
    if ctx.json {
        let rows: Vec<Value> = chars
            .iter()
            .take(take)
            .map(|(ch, stroke)| json!({ "char": ch.to_string(), "codepoint": *ch as u32, "stroke": stroke.to_string() }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "layout": km.id(),
                "title": km.title(),
                "rows": km.row_count(),
                "total_characters": chars.len(),
                "characters": rows,
            }))?
        );
    } else {
        println!(
            "{} ({}) — {} rows, {} printable characters{}",
            km.id(),
            km.title(),
            km.row_count(),
            chars.len(),
            if km.has_non_ascii() {
                ", non-ASCII script"
            } else {
                ""
            }
        );
        let mut line = String::new();
        for (ch, stroke) in chars.iter().take(take) {
            let cell = if stroke.is_plain() {
                ch.to_string()
            } else {
                format!("{ch}={stroke}")
            };
            if line.len() + cell.len() + 2 > 76 {
                println!("  {line}");
                line.clear();
            }
            if !line.is_empty() {
                line.push_str("  ");
            }
            line.push_str(&cell);
        }
        if !line.is_empty() {
            println!("  {line}");
        }
        if take < chars.len() {
            println!("  ... {} more (use --limit 0 for all)", chars.len() - take);
        }
    }
    Ok(0)
}

fn cmd_detect(ctx: &Ctx) -> Result<i32> {
    let detected = hayate_input::detect_layout();
    let effective = detected.unwrap_or("en-us");
    let env_lang = std::env::var("LC_ALL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LC_MESSAGES").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("LANG").ok().filter(|s| !s.is_empty()));
    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "detected": detected,
                "effective": effective,
                "locale": env_lang,
                "title": LayoutDb::global().require(effective).map(|k| k.title()).unwrap_or(""),
            }))?
        );
    } else {
        match detected {
            Some(id) => println!("detected layout: {id} (effective: {effective})"),
            None => println!("no layout detected from locale/config; defaulting to {effective}"),
        }
        if let Some(l) = env_lang {
            println!("  locale: {l}");
        }
    }
    Ok(0)
}

fn plan_to_json(plan: &TypePlan, hold_ms: u64) -> Value {
    let strokes: Vec<Value> = plan
        .strokes
        .iter()
        .map(|c| {
            json!({
                "chord": c.canonical(),
                "qcodes": c.to_qcodes().iter().map(|q| q.as_str()).collect::<Vec<_>>(),
                "hold_ms": hold_ms,
            })
        })
        .collect();
    let untypable: Vec<Value> = plan
        .untypable
        .iter()
        .map(|u| json!({ "char": u.ch.to_string(), "index": u.index }))
        .collect();
    json!({
        "layout": plan.layout,
        "input_chars": plan.input_chars,
        "strokes_total": plan.strokes.len(),
        "fallback_count": plan.fallback_count,
        "complete": plan.is_complete(),
        "strokes": strokes,
        "untypable": untypable,
    })
}

fn print_plan(plan: &TypePlan, hold_ms: u64) {
    println!(
        "layout {} — {} stroke(s), {} fallback, hold {} ms",
        plan.layout,
        plan.strokes.len(),
        plan.fallback_count,
        hold_ms
    );
    for (i, c) in plan.strokes.iter().enumerate() {
        if i >= 120 {
            println!("  ... {} more strokes", plan.strokes.len() - i);
            break;
        }
        println!("  {:>3}. {}", i + 1, c.canonical());
    }
    for u in &plan.untypable {
        println!(
            "  cannot type {:?} (U+{:04X}) at character {} in layout {}",
            u.ch, u.ch as u32, u.index, plan.layout
        );
    }
}

fn cmd_type(
    ctx: &Ctx,
    text: &str,
    layout: Option<&str>,
    hold_ms: Option<u64>,
    vm: Option<&str>,
    timeout_ms: u64,
) -> Result<i32> {
    let cfg_layout = config_layout(ctx);
    let layout_id = resolve_layout(layout, cfg_layout.as_deref())?;
    let plan = plan_text(text, layout_id).map_err(|e| anyhow!(e))?;
    let hold = hold_ms.unwrap_or(qmp::TYPING_HOLD_MS);

    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&plan_to_json(&plan, hold))?
        );
    } else {
        print_plan(&plan, hold);
    }
    if !plan.is_complete() {
        if vm.is_some() {
            bail!(
                "refusing to type into VM: {} character(s) untypable in layout {}",
                plan.untypable.len(),
                plan.layout
            );
        }
        return Ok(1);
    }
    if let Some(vm) = vm {
        let cmds = qmp::type_plan_commands(&plan, Some(hold));
        let sent = send_commands(vm, &cmds, timeout_ms)?;
        if !ctx.json {
            println!("typed {} stroke(s) into VM '{vm}'", sent);
        } else {
            println!("{}", json!({ "sent": sent, "vm": vm }));
        }
    }
    Ok(0)
}

fn cmd_send(
    ctx: &Ctx,
    sequence: &str,
    vm: Option<&str>,
    hold_ms: Option<u64>,
    timeout_ms: u64,
) -> Result<i32> {
    let seq = KeySequence::parse(sequence).map_err(key_err)?;
    let hold = hold_ms.unwrap_or(qmp::COMBO_HOLD_MS);
    let cmds = qmp::sequence_commands(&seq, Some(hold));
    if ctx.json && vm.is_none() {
        println!("{}", serde_json::to_string_pretty(&cmds)?);
        return Ok(0);
    }
    if !ctx.json {
        for c in seq.chords() {
            println!("{}  [{}]", c.canonical(), c.to_hmp());
        }
    }
    if let Some(vm) = vm {
        let sent = send_commands(vm, &cmds, timeout_ms)?;
        if ctx.json {
            println!("{}", json!({ "sent": sent, "vm": vm }));
        } else {
            println!("sent {sent} chord(s) to VM '{vm}'");
        }
    }
    Ok(0)
}

fn cmd_keysym(
    ctx: &Ctx,
    raw: &[String],
    layout: Option<&str>,
    vm: Option<&str>,
    hold_ms: Option<u64>,
    timeout_ms: u64,
) -> Result<i32> {
    let cfg_layout = config_layout(ctx);
    let layout_id = resolve_layout(layout, cfg_layout.as_deref())?;
    let db = LayoutDb::global();
    let km = db.require(layout_id).map_err(|e| anyhow!(e))?;
    let hold = hold_ms.unwrap_or(qmp::COMBO_HOLD_MS);
    let mut out: Vec<Value> = Vec::new();
    let mut chords: Vec<KeyChord> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for token in raw {
        let Some(value) = keysym::parse_token(token) else {
            failures.push(format!("{token}: unknown keysym"));
            continue;
        };
        match vnc::keysym_to_chord(value, km) {
            Some(chord) => {
                out.push(json!({
                    "keysym": keysym::name_of(value),
                    "value": value,
                    "chord": chord.canonical(),
                    "qcodes": chord.to_qcodes().iter().map(|q| q.as_str()).collect::<Vec<_>>(),
                }));
                chords.push(chord);
            }
            None => failures.push(format!(
                "{}: no key on layout {} produces this keysym",
                keysym::name_of(value),
                km.id()
            )),
        }
    }

    if ctx.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "layout": km.id(),
                "keysyms": out,
                "failures": failures,
            }))?
        );
    } else {
        for row in &out {
            println!(
                "{:<24} 0x{:04x} -> {}",
                row["keysym"].as_str().unwrap_or(""),
                row["value"].as_u64().unwrap_or(0),
                row["chord"].as_str().unwrap_or("")
            );
        }
        for f in &failures {
            eprintln!("error: {f}");
        }
    }
    if !failures.is_empty() {
        return Ok(1);
    }
    if let Some(vm) = vm {
        let cmds: Vec<Value> = chords
            .iter()
            .map(|c| qmp::send_key_command(c, Some(hold)))
            .collect();
        let sent = send_commands(vm, &cmds, timeout_ms)?;
        if !ctx.json {
            println!("sent {sent} keysym(s) to VM '{vm}'");
        }
    }
    Ok(0)
}

fn cmd_shortcuts(ctx: &Ctx, query: Option<&str>, tui: bool) -> Result<i32> {
    if tui {
        let filter = query.unwrap_or("").to_ascii_lowercase();
        let rows: Vec<Value> = TUI_KEYS
            .iter()
            .filter(|(k, action)| {
                filter.is_empty()
                    || k.to_ascii_lowercase().contains(&filter)
                    || action.to_ascii_lowercase().contains(&filter)
            })
            .map(|(keys, action)| json!({ "keys": keys, "action": action }))
            .collect();
        if ctx.json {
            println!("{}", serde_json::to_string_pretty(&rows)?);
        } else {
            for (k, a) in TUI_KEYS {
                if filter.is_empty()
                    || k.to_ascii_lowercase().contains(&filter)
                    || a.to_ascii_lowercase().contains(&filter)
                {
                    println!("  {:<22} {a}", k);
                }
            }
        }
        return Ok(0);
    }
    let found = shortcuts::search(query.unwrap_or(""));
    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&found)?);
    } else {
        let mut last_cat = "";
        for s in &found {
            if s.category != last_cat {
                println!("{}", s.category);
                last_cat = s.category;
            }
            println!("  {:<22} {:<28} ({})", s.keys, s.title, s.note);
        }
        println!(
            "\n{} of {} shortcuts (categories: {})",
            found.len(),
            MACOS_SHORTCUTS.len(),
            shortcuts::categories().join(", ")
        );
    }
    Ok(0)
}

fn key_err(e: KeyError) -> anyhow::Error {
    anyhow!(e.to_string())
}

fn qmp_socket_for_vm(name: &str) -> Result<PathBuf> {
    validate_vm_name(name).map_err(|e| anyhow!(e))?;
    Ok(paths::qmp_socket_path(name))
}

/// Send each QMP command in order through the C++ engine's raw execute path.
fn send_commands(name: &str, commands: &[Value], timeout_ms: u64) -> Result<usize> {
    let sock = qmp_socket_for_vm(name)?;
    if !sock.exists() {
        bail!(
            "QMP socket not found for '{name}': {} (is the VM running?)",
            sock.display()
        );
    }
    let mut sent = 0;
    for cmd in commands {
        let raw = serde_json::to_string(cmd)?;
        engine::qmp_with_args(&sock, "execute", &["--json", &raw], Some(timeout_ms))
            .map_err(|e| anyhow!("{}: {e}", command_label(cmd)))?;
        sent += 1;
    }
    Ok(sent)
}

fn command_label(cmd: &Value) -> &str {
    cmd.get("execute")
        .and_then(|v| v.as_str())
        .unwrap_or("QMP command")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_resolution_priority() {
        assert_eq!(
            resolve_layout(Some("ru_RU.UTF-8"), Some("de")).unwrap(),
            "ru"
        );
        assert_eq!(resolve_layout(None, Some("de")).unwrap(), "de");
        assert_eq!(
            resolve_layout(None, None).unwrap(),
            hayate_input::detect_layout().unwrap_or("en-us")
        );
        let err = resolve_layout(Some("xx-nope"), Some("de")).unwrap_err();
        assert!(err.to_string().contains("unknown keyboard layout"));
        assert!(err.to_string().contains("xx-nope"));
    }

    #[test]
    fn plan_json_shape() {
        let plan = plan_text("Hi!", "en-us").unwrap();
        let v = plan_to_json(&plan, 12);
        assert_eq!(v["layout"], "en-us");
        assert_eq!(v["complete"], true);
        assert_eq!(v["strokes_total"], 3);
        assert_eq!(v["strokes"][0]["chord"], "shift+h");
        assert!(v["untypable"].as_array().unwrap().is_empty());
    }

    #[test]
    fn command_label_reads_execute() {
        let cmd = qmp::send_key_command(&KeyChord::parse("esc").unwrap(), None);
        assert_eq!(command_label(&cmd), "send-key");
        assert_eq!(command_label(&json!({})), "QMP command");
    }

    #[test]
    fn socket_validation_rejects_bad_names() {
        assert!(qmp_socket_for_vm("../evil").is_err());
        assert!(qmp_socket_for_vm("sonoma").is_ok());
    }
}
