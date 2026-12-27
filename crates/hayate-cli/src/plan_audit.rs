//! `wsm-linux plan-audit` — inspect a saved `plan.json` for optimisation and
//! security hints, and optionally compare it with a baseline plan.
//!
//! Unlike `wsm-linux plan`, this command never invokes the C++ engine, so it can
//! audit plans copied from another machine, CI artifacts or bug reports.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use hayate_proto::plan_report::{argv_strings, diff_plans, hints, render_report, PlanFeatures};
use serde_json::{json, Value};

use super::{util, Ctx};

pub(crate) fn load_plan(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("cannot read plan file {}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .with_context(|| format!("invalid JSON in {}", path.display()))?;
    if !value.is_object() {
        bail!("{} is not a plan object", path.display());
    }
    Ok(value)
}

/// Run the audit command. Returns 0 on success even when hints are present;
/// warnings are informational so CI can archive reports without failing.
pub fn cmd_plan_audit(ctx: &Ctx, plan_path: &Path, diff_path: Option<&Path>) -> Result<i32> {
    let plan = load_plan(plan_path)?;
    let features = PlanFeatures::from_plan(&plan);
    if features.is_empty() && plan.get("argv").is_none() {
        return Err(anyhow!(
            "{} does not look like a Hayate plan (no features or argv)",
            plan_path.display()
        ));
    }
    let argv = argv_strings(&plan);
    let findings = hints(&features);
    let changes = match diff_path {
        Some(path) => {
            let baseline = load_plan(path)?;
            Some(diff_plans(&baseline, &plan))
        }
        None => None,
    };

    if ctx.json {
        let mut out = json!({
            "plan": plan_path,
            "features": features,
            "hints": findings,
            "argv_count": argv.len(),
        });
        if let Some(changes) = &changes {
            out["diff"] = json!(changes);
        }
        util::print_json(&out)?;
        return Ok(0);
    }

    for line in render_report(&features, &argv) {
        println!("{line}");
    }
    if let (Some(path), Some(changes)) = (diff_path, &changes) {
        println!();
        println!("Diff vs {} ({} change(s)):", path.display(), changes.len());
        if changes.is_empty() {
            println!("  (identical)");
        } else {
            for change in changes {
                println!(
                    "  {:<12} {} -> {}",
                    change.field, change.before, change.after
                );
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_file(tag: &str, body: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "hayate-plan-audit-{tag}-{}-{nanos}.json",
            std::process::id()
        ));
        fs::write(&path, body).expect("write temp plan");
        path
    }

    #[test]
    fn rejects_invalid_json_and_non_objects() {
        let bad = temp_file("bad", "{not json");
        assert!(load_plan(&bad).is_err());
        let _ = fs::remove_file(&bad);
        let array = temp_file("array", "[1, 2, 3]");
        assert!(load_plan(&array).is_err());
        let _ = fs::remove_file(&array);
        let empty = temp_file("empty", "{}");
        let ctx = Ctx {
            json: false,
            config_path: None,
        };
        assert!(cmd_plan_audit(&ctx, &empty, None).is_err());
        let _ = fs::remove_file(&empty);
    }

    #[test]
    fn accepts_plan_with_argv_only() {
        let plan = temp_file("argv-only", r#"{"argv":["-enable-kvm","-cpu","host"]}"#);
        let ctx = Ctx {
            json: true,
            config_path: None,
        };
        assert_eq!(cmd_plan_audit(&ctx, &plan, None).unwrap(), 0);
        let _ = fs::remove_file(&plan);
    }
}
