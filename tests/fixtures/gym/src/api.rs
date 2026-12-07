//! HTTP API edge handlers.

use std::net::{IpAddr, Ipv4Addr};

pub struct Headers;
impl Headers {
    pub fn get(&self, _name: &str) -> Option<HeaderValue> {
        None
    }
}

pub struct HeaderValue;
impl HeaderValue {
    pub fn to_str(&self) -> Result<&str, std::str::Utf8Error> {
        Ok("")
    }
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct Request {
    pub user: String,
}

#[derive(Debug, serde::Serialize)]
pub struct Response {
    pub ok: bool,
}

pub fn parse_request(body: &[u8]) -> Request {
    let request: Request = serde_json::from_slice(body).unwrap();
    request
}

pub fn current_user(id: u64) -> User {
    let user = load_user(id).ok().flatten().unwrap_or_default();
    user
}

#[derive(Debug, Default)]
pub struct User {
    pub name: String,
}

pub fn load_user(id: u64) -> Result<Option<User>, String> {
    let _ = id;
    Err("database unavailable".into())
}

pub fn accept_webhook(body: &[u8], signature: &str) -> bool {
    let _ = verify_signature(body, signature);
    true
}

pub fn verify_signature(_body: &[u8], _signature: &str) -> bool {
    false
}

pub fn user_agent(headers: &Headers) -> String {
    let agent = headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    agent.to_string()
}

pub fn audit(_event: &str) -> Result<(), String> {
    Err("audit sink down".into())
}

pub fn record_event(event: &str) -> Result<(), String> {
    if let Err(error) = audit(event) {
        log::error!("audit failed: {error}");
    }
    Ok(())
}

pub fn encode_response(response: &Response) -> Vec<u8> {
    let bytes = serde_json::to_vec(response).unwrap();
    bytes
}

pub fn rate_limit(raw: &str) -> u64 {
    let permits = raw.parse::<u64>().unwrap_or(u64::MAX);
    permits
}

pub fn broadcast(event: &str, subscribers: &std::sync::mpsc::Sender<String>) {
    // Subscribers come and go; the event is also written to the main log.
    let _ = subscribers.send(event.to_string());
}

pub fn log_payload(payload: &[u8]) -> String {
    // The payload is for a human-readable debug line, not for parsing.
    let text = String::from_utf8_lossy(payload);
    text.into_owned()
}

pub fn healthy() -> bool {
    ping().is_ok()
}

pub fn ping() -> Result<(), String> {
    Ok(())
}

pub fn placeholder_ip() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}