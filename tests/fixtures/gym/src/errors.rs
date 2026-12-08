//! Error-path helpers used by importers and the HTTP edge.
//!
//! This file is data for the Errwise gym. It is not compiled. It deliberately
//! contains defect shapes next to twins that look similar but are safe.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub type Headers = HashMap<String, String>;

#[derive(Debug, Default)]
pub struct Profile {
    pub name: String,
    pub email: String,
}

#[derive(Debug)]
pub struct Document {
    pub id: u64,
    pub title: String,
    pub body: String,
}

pub fn parse_count(raw: &str) -> Result<u32, String> {
    raw.parse::<u32>()
        .map_err(|error| format!("could not parse count: {error}"))
}

pub fn count_or_zero(raw: &str) -> u32 {
    // A missing count is the documented zero value in this report.
    raw.parse().unwrap_or(0)
}

pub fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for pair in text.as_bytes().chunks(2) {
        let byte = u8::from_str_radix(std::str::from_utf8(pair).unwrap_or(""), 16)
            .map_err(|_| "invalid hex".to_string())?;
        out.push(byte);
    }
    Ok(out)
}

pub fn decode_hex_context(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for pair in text.as_bytes().chunks(2) {
        let digits = std::str::from_utf8(pair).map_err(|error| error.to_string())?;
        let byte = u8::from_str_radix(digits, 16)
            .map_err(|error| format!("invalid hex byte {digits:?}: {error}"))?;
        out.push(byte);
    }
    Ok(out)
}

pub fn load_any(path: &Path) -> Result<serde_json::Value, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::Value::Null);
    Ok(value)
}

pub fn load_typed(path: &Path) -> Result<Profile, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

pub fn write_report(dir: &Path, name: &str, body: &str) -> Result<(), String> {
    let data = dir.join(format!("{name}.json"));
    let meta = dir.join(format!("{name}.meta"));
    fs::write(&data, body).map_err(|error| error.to_string())?;
    fs::write(&meta, body.len().to_string()).map_err(|error| error.to_string())?;
    Ok(())
}

pub fn write_report_atomic(dir: &Path, name: &str, body: &str) -> Result<(), String> {
    let data = dir.join(format!("{name}.json"));
    let tmp = dir.join(format!("{name}.json.tmp"));
    fs::write(&tmp, body).map_err(|error| error.to_string())?;
    let renamed = fs::rename(&tmp, &data);
    if renamed.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(())
}

pub fn write_report_atomic_safe(dir: &Path, name: &str, body: &str) -> Result<(), String> {
    let data = dir.join(format!("{name}.json"));
    let tmp = dir.join(format!("{name}.json.tmp"));
    fs::write(&tmp, body).map_err(|error| error.to_string())?;
    fs::rename(&tmp, &data).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        error.to_string()
    })
}

pub fn purge_account(root: &Path, account: u64) -> Result<(), String> {
    let dir = root.join(account.to_string());
    delete_account_rows(account)?;
    for entry in fs::read_dir(&dir).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        fs::remove_file(path).map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn purge_account_safe(root: &Path, account: u64) -> Result<(), String> {
    let dir = root.join(account.to_string());
    for entry in fs::read_dir(&dir).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        fs::remove_file(path).map_err(|error| error.to_string())?;
    }
    delete_account_rows(account)
}

fn delete_account_rows(account: u64) -> Result<(), String> {
    let _ = account;
    Ok(())
}

pub fn publish_bundle(client: &Client, dir: &Path) -> Result<(), String> {
    let staging = dir.join("staging");
    fs::create_dir_all(&staging).map_err(|error| error.to_string())?;
    let bundle = fs::read(dir.join("bundle.tar")).map_err(|error| error.to_string())?;
    client.upload(&bundle)
}

pub fn publish_bundle_safe(client: &Client, dir: &Path) -> Result<(), String> {
    let staging = dir.join("staging");
    fs::create_dir_all(&staging).map_err(|error| error.to_string())?;
    let result = fs::read(dir.join("bundle.tar"))
        .map_err(|error| error.to_string())
        .and_then(|bundle| client.upload(&bundle));
    let _ = fs::remove_dir_all(&staging);
    result
}

pub struct Client;

impl Client {
    pub fn upload(&self, _bytes: &[u8]) -> Result<(), String> {
        Err("offline".into())
    }
}

pub fn fetch_profile(client: &Client, id: u64) -> Result<Profile, String> {
    let Ok(response) = client.get_profile(id) else {
        return Ok(Profile::default());
    };
    Ok(response)
}

impl Client {
    pub fn get_profile(&self, _id: u64) -> Result<Profile, String> {
        Err("offline".into())
    }
}

pub fn fetch_profile_strict(client: &Client, id: u64) -> Result<Profile, String> {
    match client.get_profile(id) {
        Ok(profile) => Ok(profile),
        Err(error) => Err(format!("profile {id}: {error}")),
    }
}

pub fn upload_with_retry(client: &Client, bytes: &[u8]) -> Result<(), String> {
    let mut last = String::new();
    for _attempt in 0..3 {
        match client.upload(bytes) {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
}

pub fn upload_with_retry_safe(client: &Client, bytes: &[u8], idempotent: bool) -> Result<(), String> {
    if !idempotent {
        return client.upload(bytes);
    }
    let mut last = String::new();
    for _attempt in 0..3 {
        match client.upload(bytes) {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
}

pub fn upload_attachment(client: &Client, bytes: &[u8]) -> Result<(), String> {
    client.upload(bytes)
}

pub fn rotate_key(client: &Client, _key: &str) -> Result<(), String> {
    client.upload(b"key").map_err(|_| "rotation failed".to_string())
}

pub fn rotate_key_safe(client: &Client, key: &str) -> Result<(), String> {
    client
        .upload(key.as_bytes())
        .map_err(|error| format!("rotate key: {error}"))
}

pub fn drop_session(conn: &Connection, id: u64) {
    let _ = conn.delete_session(id);
}

pub struct Connection;

impl Connection {
    pub fn delete_session(&self, _id: u64) -> Result<(), String> {
        Ok(())
    }
}

pub struct Backoff;

impl Backoff {
    pub fn delay(&self, attempt: u32) -> u64 {
        let base = 2u64.pow(attempt);
        if base > 30 {
            panic!("backoff overflow");
        }
        base
    }
}

pub fn next_attempt(backoff: &Backoff, attempt: u32) -> u64 {
    backoff.delay(attempt)
}

pub fn next_attempt_safe(backoff: &Backoff, attempt: u32) -> Option<u64> {
    let shift = u32::try_from(attempt).ok()?;
    let base = 2u64.checked_pow(shift)?;
    (base <= 30).then_some(base)
}

pub fn sync_remote(client: &Client, id: u64) -> Result<Vec<String>, String> {
    if client.fetch_names(id).is_err() {
        log::warn!("name fetch failed for {id}");
    }
    let names = match client.fetch_names(id) {
        Ok(names) => names,
        Err(_) => Vec::new(),
    };
    Ok(names)
}

pub fn record_remote_failure(client: &Client, id: u64) -> Result<(), String> {
    if let Err(error) = client.fetch_names(id) {
        log::error!("name fetch failed for {id}: {error}");
    }
    Ok(())
}

impl Client {
    pub fn fetch_names(&self, _id: u64) -> Result<Vec<String>, String> {
        Err("offline".into())
    }
}

pub fn save_document(dir: &Path, doc: &Document) -> Result<(), String> {
    let encoded = encode_document(doc)?;
    write_report(dir, &doc.id.to_string(), &encoded)
}

fn encode_document(doc: &Document) -> Result<String, String> {
    let mut out = String::new();
    out.push_str(&doc.id.to_string());
    out.push('\n');
    out.push_str(&doc.title);
    Ok(out)
}

pub fn touch_cache(path: &Path) {
    // The cache is rebuilt from source on the next start, so a missing entry
    // is expected and must not fail the caller.
    let _ = fs::remove_file(path);
}

pub fn save_report_default(path: &Path, value: &serde_json::Value) -> Result<(), io::Error> {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    // An empty JSON document is still a complete report in this format.
    fs::write(path, bytes)
}

pub fn lookup_setting(raw: Option<&str>) -> u64 {
    // The caller documents 30 seconds when the setting is absent.
    raw.and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(30)
}

pub fn import_rows(path: &Path) -> Result<Vec<String>, String> {
    let text = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        rows.push(line.to_string());
    }
    Ok(rows)
}

pub fn path_join(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

pub fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), io::Error> {
    let mut file = fs::File::create(path)?;
    use std::io::Write;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub fn write_atomically_unchecked(path: &Path, bytes: &[u8]) -> Result<(), io::Error> {
    let mut file = fs::File::create(path)?;
    use std::io::Write;
    file.write_all(bytes)?;
    Ok(())
}

pub fn read_config_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|_| "read failed".to_string())?;
    String::from_utf8(bytes).map_err(|_| "decode failed".to_string())
}

pub fn read_config_text_context(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    String::from_utf8(bytes).map_err(|error| format!("decode {}: {error}", path.display()))
}

pub fn load_profile(path: &Path) -> Option<Profile> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn load_profile_typed(path: &Path) -> Result<Option<Profile>, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| error.to_string())
}

pub fn store_pair(dir: &Path, key: &str, value: &str) -> Result<(), String> {
    fs::write(dir.join(format!("{key}.key")), key).map_err(|error| error.to_string())?;
    fs::write(dir.join(format!("{key}.value")), value).map_err(|error| error.to_string())?;
    Ok(())
}

pub fn store_pair_atomic(dir: &Path, key: &str, value: &str) -> Result<(), String> {
    let key_path = dir.join(format!("{key}.key"));
    let value_path = dir.join(format!("{key}.value"));
    let result = fs::write(&key_path, key)
        .map_err(|error| error.to_string())
        .and_then(|()| fs::write(&value_path, value).map_err(|error| error.to_string()));
    if result.is_err() {
        let _ = fs::remove_file(&key_path);
        let _ = fs::remove_file(&value_path);
    }
    result
}

pub fn remove_workspace(dir: &Path) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|error| error.to_string())?;
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.is_dir() {
            fs::remove_dir_all(&path).map_err(|error| error.to_string())?;
        } else {
            fs::remove_file(&path).map_err(|error| error.to_string())?;
        }
    }
    fs::remove_dir(dir).map_err(|error| error.to_string())
}

pub fn remove_workspace_best_effort(dir: &Path) {
    // The workspace is a scratch directory and is recreated on demand.
    let _ = fs::remove_dir_all(dir);
}

pub fn close_connection(conn: Connection) -> Result<(), String> {
    conn.close()
}

pub fn close_connection_logged(conn: Connection) {
    if let Err(error) = conn.close() {
        log::debug!("close failed: {error}");
    }
}

impl Connection {
    pub fn close(self) -> Result<(), String> {
        Ok(())
    }
}

pub fn parse_port(raw: &str) -> Result<u16, String> {
    raw.parse::<u16>().map_err(|error| error.to_string())
}

pub fn parse_port_or_default(raw: &str) -> u16 {
    // The service listens on 8080 when no port is configured.
    raw.parse().unwrap_or(8080)
}

pub fn collect_results(paths: &[PathBuf]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for path in paths {
        let text = fs::read_to_string(path).map_err(|error| error.to_string())?;
        out.push(text);
    }
    Ok(out)
}

pub fn collect_results_lenient(paths: &[PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    for path in paths {
        if let Ok(text) = fs::read_to_string(path) {
            out.push(text);
        }
    }
    out
}

pub fn flush_and_sync(file: &mut fs::File, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    file.flush().map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())
}

pub fn flush_only(file: &mut fs::File, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    let _ = file.sync_all();
    file.flush().map_err(|error| error.to_string())
}

pub fn retry_upload(client: &Client, bytes: &[u8]) -> Result<(), String> {
    for _attempt in 0..5 {
        if client.upload(bytes).is_ok() {
            return Ok(());
        }
    }
    Err("upload failed".into())
}

pub fn retry_upload_status(client: &Client, bytes: &[u8]) -> Result<(), String> {
    let mut last = None;
    for _attempt in 0..5 {
        match client.upload(bytes) {
            Ok(()) => return Ok(()),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| "upload failed".into()))
}

pub fn load_json_or_default(path: &Path) -> serde_json::Value {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        Err(_) => serde_json::Value::Null,
    }
}

pub fn load_json_strict(path: &Path) -> Result<serde_json::Value, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

pub fn archive_name(name: &str) -> String {
    format!("{name}.tar")
}

pub fn truncate_to_fit(value: String, max: usize) -> String {
    if value.len() <= max {
        return value;
    }
    value.chars().take(max).collect()
}

pub fn write_manifest(dir: &Path, entries: &[String]) -> Result<(), String> {
    let mut text = String::new();
    for entry in entries {
        text.push_str(entry);
        text.push('\n');
    }
    fs::write(dir.join("MANIFEST"), text).map_err(|error| error.to_string())?;
    Ok(())
}

pub fn write_manifest_then_marker(dir: &Path, entries: &[String]) -> Result<(), String> {
    write_manifest(dir, entries)?;
    fs::write(dir.join("READY"), b"ready").map_err(|error| error.to_string())?;
    Ok(())
}

pub fn load_settings(path: &Path) -> Result<serde_json::Value, String> {
    let bytes = fs::read(path).map_err(|error| format!("settings {}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("settings {}: {error}", path.display()))
}

pub fn load_settings_generic(path: &Path) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let bytes = fs::read(path)?;
    let value = serde_json::from_slice(&bytes)?;
    Ok(value)
}

pub fn load_settings_erased(path: &Path) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let bytes = fs::read(path)?;
    let value = serde_json::from_slice(&bytes).map_err(|error| {
        let _ = error;
        "settings invalid"
    })?;
    Ok(value)
}

pub fn parse_endpoint(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty endpoint".into());
    }
    Ok(trimmed.to_string())
}

pub fn parse_endpoint_fallback(raw: &str) -> String {
    // The caller treats an empty endpoint as the local default.
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "http://localhost".to_string();
    }
    trimmed.to_string()
}

pub fn read_cache_entry(path: &Path) -> Option<Vec<u8>> {
    fs::read(path).ok()
}

pub fn read_cache_entry_strict(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("cache {}: {error}", path.display()))
}

pub fn convert_batch(inputs: &[String]) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for input in inputs {
        let value = input
            .parse::<u32>()
            .map_err(|_| "one value was not a number".to_string())?;
        out.push(value);
    }
    Ok(out)
}

pub fn convert_batch_indexed(inputs: &[String]) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for (index, input) in inputs.iter().enumerate() {
        let value = input
            .parse::<u32>()
            .map_err(|error| format!("value {index} ({input:?}): {error}"))?;
        out.push(value);
    }
    Ok(out)
}

pub fn save_user(path: &Path, name: &str) -> Result<(), String> {
    let json = serde_json::to_vec(name).map_err(|error| error.to_string())?;
    fs::write(path, json).map_err(|error| error.to_string())?;
    Ok(())
}

pub fn save_user_unchecked(path: &Path, name: &str) -> Result<(), String> {
    let json = serde_json::to_vec(name).map_err(|error| error.to_string())?;
    let _ = fs::write(path, json);
    Ok(())
}
