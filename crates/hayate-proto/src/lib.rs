//! Shared building blocks for the Hayate toolchain: paths, configuration, VM
//! state, wrappers around the C++ engine and the daemon RPC protocol.

pub mod config;
pub mod engine;
pub mod events;
pub mod history;
pub mod paths;
pub mod plan_report;
pub mod rpc;
pub mod state;
pub mod units;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Validate a VM name: 1-64 chars, `[A-Za-z0-9]` first, then `[A-Za-z0-9._-]`.
/// Rejects path traversal and empty names.
pub fn validate_vm_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("VM name must be 1-64 characters long".into());
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err("VM name must start with an ASCII letter or digit".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return Err("VM name may only contain ASCII letters, digits, '.', '_' and '-'".into());
    }
    if name.contains("..") {
        return Err("VM name must not contain '..'".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_name_rules() {
        assert!(validate_vm_name("macos").is_ok());
        assert!(validate_vm_name("work-14.sequoia").is_ok());
        assert!(validate_vm_name("").is_err());
        assert!(validate_vm_name("../x").is_err());
        assert!(validate_vm_name("a/b").is_err());
        assert!(validate_vm_name("-bad").is_err());
        assert!(validate_vm_name("a..b").is_err());
        assert!(validate_vm_name(&"a".repeat(65)).is_err());
    }
}
