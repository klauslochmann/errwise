//! Outbound HTTP helpers.

use std::fs;
use std::path::Path;

use serde_json::Value;

pub struct Response {
    pub status: u16,
    body: String,
}

impl Response {
    pub async fn text(self) -> Result<String, String> {
        Ok(self.body)
    }
}

pub struct Client;

impl Client {
    pub async fn get(&self, _url: &str) -> Request {
        Request
    }

    pub async fn post(&self, _url: &str) -> Request {
        Request
    }
}

pub struct Request;

impl Request {
    pub async fn send(self) -> Result<Response, String> {
        Err("not connected".into())
    }

    pub fn json(self, _value: &Value) -> Self {
        self
    }
}

pub async fn fetch_title(client: &Client, url: &str) -> Result<String, String> {
    let response = client.get(url).send().await.unwrap();
    let body = response.text().await?;
    Ok(body)
}

pub async fn fetch_json(client: &Client, url: &str) -> Result<Value, String> {
    let response = client.get(url).send().await?;
    let body = response.text().await?;
    let payload: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    Ok(payload)
}

pub async fn fetch_with_retry(client: &Client, url: &str) -> Result<Vec<u8>, String> {
    for _ in 0..3 {
        match client.get(url).send().await {
            Ok(response) => {
                if response.status == 200 {
                    return Ok(response.text().await?.into_bytes());
                }
            }
            Err(_) => continue,
        }
    }
    Err("retry budget exhausted".into())
}

pub async fn fetch_or_empty(client: &Client, url: &str) -> Result<Vec<u8>, String> {
    match client.get(url).send().await {
        Ok(response) => Ok(response.text().await?.into_bytes()),
        Err(_) => return Ok(Vec::new()),
    }
}

pub async fn download(client: &Client, url: &str, path: &Path) -> Result<(), String> {
    let bytes = client.get(url).send().await?.text().await?.into_bytes();
    std::fs::write(path, &bytes).unwrap();
    Ok(())
}

pub async fn send_event(client: &Client, url: &str, event: &Value) {
    let _ = client.post(url).json(event).send().await;
}

pub async fn deliver(event: &Value) -> Result<(), String> {
    let _ = event;
    Ok(())
}

pub async fn notify(event: &Value) -> Result<(), String> {
    if let Err(error) = deliver(event).await {
        log::warn!("delivery failed: {error}");
    }
    Ok(())
}

pub async fn upload_archive(client: &Client, url: &str, archive: &Path) -> Result<(), String> {
    let _bytes = client.get(url).send().await?.text().await?.into_bytes();
    let _ = fs::remove_file(archive);
    Ok(())
}

pub async fn cached_lookup(cache: &Cache, key: &str) -> Option<String> {
    match cache.load(key) {
        Ok(value) => Some(value),
        Err(error) => {
            log::debug!("cache lookup skipped: {error}");
            None
        }
    }
}

pub struct Cache;

impl Cache {
    pub fn load(&self, _key: &str) -> Result<String, String> {
        Err("miss".into())
    }
}

pub async fn abort_partial(path: &Path) {
    let _ = tokio::fs::remove_file(path).await;
}