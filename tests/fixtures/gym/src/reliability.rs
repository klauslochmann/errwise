//! Reliability fixtures: retry safety, deadlines, bounded work and sharing.
//!
//! This file is data for the Errwise gym. It is not compiled and deliberately
//! contains reliability defects next to safe implementations.

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Payment;
pub struct Receipt;
pub struct Message;
pub struct Cache {
    entries: Vec<Vec<u8>>,
}

impl Payment {
    pub fn charge(&self, _cents: u64) -> Result<Receipt, String> {
        Ok(Receipt)
    }

    pub fn charge_idempotent(
        &self,
        _cents: u64,
        _idempotency_key: &str,
    ) -> Result<Receipt, String> {
        Ok(Receipt)
    }
}

impl Message {
    pub fn send(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Cache {
    pub fn get(&self, _key: &str) -> Option<&Vec<u8>> {
        None
    }
}

pub fn charge_with_retry(payment: &Payment, cents: u64) -> Result<Receipt, String> {
    let mut last_error = String::new();
    for _attempt in 0..3 {
        match payment.charge(cents) {
            Ok(receipt) => return Ok(receipt),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

pub fn charge_with_idempotency(
    payment: &Payment,
    cents: u64,
    idempotency_key: &str,
) -> Result<Receipt, String> {
    payment.charge_idempotent(cents, idempotency_key)
}

pub async fn fetch_without_deadline(url: &str) -> Result<String, String> {
    let response = reqwest::get(url).await.map_err(|error| error.to_string())?;
    response.text().await.map_err(|error| error.to_string())
}

pub async fn fetch_with_deadline(url: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    response.text().await.map_err(|error| error.to_string())
}

pub fn read_unbounded(reader: &mut dyn Read) -> Vec<u8> {
    let mut all = Vec::new();
    reader.read_to_end(&mut all).unwrap();
    all
}

pub fn read_bounded(reader: &mut dyn Read, limit: u64) -> Vec<u8> {
    let mut all = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut all)
        .unwrap();
    all
}

pub fn retry_forever(message: &Message) -> Result<(), String> {
    loop {
        if message.send().is_ok() {
            return Ok(());
        }
    }
}

pub fn retry_with_budget(message: &Message) -> Result<(), String> {
    let mut last_error = String::new();
    for _attempt in 0..3 {
        match message.send() {
            Ok(()) => return Ok(()),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

pub static REQUESTS: AtomicU64 = AtomicU64::new(0);
pub static mut BALANCE: u64 = 0;

pub fn record_request() {
    REQUESTS.fetch_add(1, Ordering::SeqCst);
}

pub fn add_balance_unsynchronized(amount: u64) {
    unsafe {
        BALANCE += amount;
    }
}

pub fn cache_lookup(cache: &Arc<Mutex<Cache>>, key: &str) -> Option<Vec<u8>> {
    let guard = cache.lock().unwrap();
    guard.get(key).cloned()
}
