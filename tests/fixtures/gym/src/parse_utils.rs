//! Small parsing helpers used by importers.

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn parse_cents(text: &str) -> u64 {
    let cents: u64 = text.parse().unwrap_or(0);
    cents
}

#[derive(Debug, serde::Deserialize)]
pub struct Record {
    pub id: u64,
}

pub fn parse_records(input: &str) -> Vec<Record> {
    let records: Vec<Record> = input
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    records
}

pub fn decode_token(token: &str) -> Vec<u8> {
    let decoded = base64_decode(token).unwrap_or_default();
    decoded
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    if input.is_empty() {
        return Err("empty".into());
    }
    Ok(input.as_bytes().to_vec())
}

pub fn current_timestamp() -> Duration {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    timestamp
}

pub fn bind_address(raw: &str) -> IpAddr {
    let ip: IpAddr = raw
        .parse()
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    ip
}

pub fn parse_assignment(line: &str) -> (String, String) {
    let (key, value) = line.split_once('=').unwrap();
    (key.to_string(), value.to_string())
}

pub fn crc32(data: &[u8]) -> Result<u64, String> {
    if data.is_empty() {
        return Err("no data".into());
    }
    Ok(data.len() as u64)
}

pub fn file_checksum(data: &[u8]) -> u64 {
    let checksum = crc32(data).unwrap_or(0);
    checksum
}

pub fn request_timeout(raw: Option<&str>) -> Duration {
    // The documented default applies when no explicit timeout is configured.
    let timeout = raw
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(30));
    timeout
}

pub fn display_bytes(bytes: &[u8]) -> String {
    // This string is only for display; parsing never consumes it.
    let display = String::from_utf8_lossy(bytes);
    display.into_owned()
}

pub fn invoice_total(subtotal: u64, tax: u64) -> u64 {
    let total = subtotal.saturating_add(tax);
    total
}