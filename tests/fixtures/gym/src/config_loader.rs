//! Configuration loading for the example service.
//!
//! The fixtures in this directory are data for the Errwise gym. They are not
//! compiled and are intentionally allowed to contain error-handling and reliability defects.

use std::env;
use std::fs;
use std::io::Write;
use std::path::Path;

#[derive(Debug, Default, serde::Deserialize)]
pub struct Config {
    pub listen: String,
    pub workers: usize,
}

pub fn load_config(path: &Path) -> Config {
    let text = fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_else(|_| Config::default())
}

pub fn save_config(path: &Path, config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    let serialized = serde_json::to_string_pretty(config)?;
    let _ = fs::write(path, serialized);
    Ok(())
}

pub fn record_saved(audit: &mut dyn Write, path: &Path) {
    let _ = writeln!(audit, "saved {}", path.display());
}

pub fn make_readable(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions).ok();
    Ok(())
}

pub fn load_allowlist(path: &Path) -> Vec<String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return Vec::new(),
    };
    let entries: Vec<String> = serde_json::from_slice(&bytes).unwrap_or_default();
    entries
}

pub fn load_with_backup(path: &Path, backup: &Path) -> Vec<u8> {
    let data = fs::read(path).or_else(|_| fs::read(backup)).unwrap_or_default();
    data
}

pub fn warn_operator(message: &str) {
    // Diagnostics are best-effort: failing to write a warning must not change
    // the outcome of the operation that is already reporting.
    let _ = writeln!(std::io::stderr(), "config warning: {message}");
}

pub fn configured_port() -> u16 {
    // An absent or malformed PORT is an operator convenience case, not an
    // error: the documented default applies.
    let port = env::var("PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8080);
    port
}

pub fn remove_temporary(path: &Path) {
    // The file is only a leftover from an earlier, already finished attempt.
    let _ = fs::remove_file(path);
}