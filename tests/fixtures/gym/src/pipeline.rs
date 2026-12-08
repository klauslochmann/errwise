//! Cross-module flows.
//!
//! This file is data for the Errwise gym. It is not compiled. Each case is only
//! correct or wrong in combination with the error contract of a helper in
//! `errors.rs`, so reviewing one file alone is not enough.

use std::fs;
use std::path::Path;

use crate::errors::{load_profile_typed, record_remote_failure, Client};

pub fn import_users(dir: &Path) -> Result<usize, String> {
    let mut imported = 0;
    for entry in fs::read_dir(dir).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        let profile = match load_profile_typed(&path) {
            Ok(Some(profile)) => profile,
            Ok(None) | Err(_) => continue,
        };
        imported += 1;
        let _ = profile;
    }
    Ok(imported)
}

pub fn import_users_strict(dir: &Path) -> Result<usize, String> {
    let mut imported = 0;
    for entry in fs::read_dir(dir).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        match load_profile_typed(&path) {
            Ok(Some(_)) => imported += 1,
            Ok(None) => continue,
            Err(error) => return Err(format!("import {}: {error}", path.display())),
        }
    }
    Ok(imported)
}

pub fn drain_one(client: &Client, id: u64) -> Result<(), String> {
    record_remote_failure(client, id)?;
    acknowledge(id);
    Ok(())
}

pub fn drain_one_strict(client: &Client, id: u64) -> Result<(), String> {
    client.fetch_names(id)?;
    acknowledge(id);
    Ok(())
}

fn acknowledge(id: u64) {
    let _ = id;
}
