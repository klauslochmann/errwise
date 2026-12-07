//! Persistence helpers.

use std::fs;
use std::path::Path;

pub struct Connection;
pub struct Transaction;

impl Connection {
    pub fn execute(&self, _sql: &str, _params: [(); 0]) -> Result<usize, String> {
        Ok(0)
    }

    pub fn execute_batch(&self, _sql: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn query_row<T>(&self, _sql: &str, _id: u64, _f: impl Fn(&Row) -> T) -> Result<T, String> {
        Err("no row".into())
    }

    pub fn prepare(&self, _sql: &str) -> Result<Statement, String> {
        Ok(Statement)
    }
}

pub struct Statement;
impl Statement {
    pub fn query_map<T>(&self, _params: [(); 0], _f: impl Fn(&Row) -> T) -> Result<Rows<T>, String> {
        Ok(Rows(Vec::new()))
    }
}

pub struct Rows<T>(Vec<T>);
impl<T> Rows<T> {
    pub fn filter_map<U>(self, _f: impl Fn(Result<T, String>) -> Option<U>) -> std::vec::IntoIter<U> {
        Vec::new().into_iter()
    }
    pub fn collect<C: FromIterator<U>>(self) -> C {
        Vec::new().into_iter().collect()
    }
}

impl<T> Iterator for Rows<T> {
    type Item = Result<T, String>;
    fn next(&mut self) -> Option<Self::Item> {
        None
    }
}

pub struct Row;
impl Row {
    pub fn get<T>(&self, _index: usize) -> Result<T, String> {
        Err("bad column".into())
    }
}

impl Transaction {
    pub fn commit(self) -> Result<(), String> {
        Ok(())
    }

    pub fn rollback(self) -> Result<(), String> {
        Ok(())
    }
}

pub fn clear_sessions(conn: &Connection) {
    let _ = conn.execute("DELETE FROM sessions", []);
}

pub fn list_names(conn: &Connection) -> Vec<String> {
    let stmt = match conn.prepare("SELECT name FROM users") {
        Ok(stmt) => stmt,
        Err(_) => return Vec::new(),
    };
    let names: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    names
}

pub fn find_user(conn: &Connection, id: u64) -> Option<String> {
    let user = conn
        .query_row("SELECT name FROM users WHERE id = ?", id, |row| row.get(0))
        .optional()
        .unwrap_or(None);
    user
}

pub trait OptionalRow<T> {
    fn optional(self) -> Result<Option<T>, String>;
}
impl<T> OptionalRow<T> for Result<T, String> {
    fn optional(self) -> Result<Option<T>, String> {
        Ok(self.ok())
    }
}

pub fn commit_order(tx: Transaction) {
    let _ = tx.commit();
}

pub const MIGRATION: &str = "CREATE TABLE IF NOT EXISTS audit (id INTEGER)";

pub fn migrate(conn: &Connection) {
    conn.execute_batch(MIGRATION).unwrap_or_else(|error| {
        log::error!("migration failed: {error}");
    });
}

pub fn copy_database(source: &Path, target: &Path) -> u64 {
    let copied = fs::copy(source, target).unwrap_or(0);
    copied
}

pub fn rollback_quietly(tx: Transaction) {
    let _ = tx.rollback();
}

pub fn user_count(row: &Row) -> i64 {
    let count: i64 = row.get(0).unwrap_or(0);
    count
}

pub fn clear_scratch(conn: &Connection) {
    // Scratch rows are disposable and are rebuilt at the next start.
    let _ = conn.execute("DELETE FROM scratch", []);
}

pub fn checkpoint(conn: &Connection) {
    if let Err(error) = conn.execute_batch("PRAGMA wal_checkpoint") {
        log::debug!("checkpoint skipped: {error}");
    }
}

pub fn remove_stale_lock(path: &Path) {
    let _ = fs::remove_file(path);
}