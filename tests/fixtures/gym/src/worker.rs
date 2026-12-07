//! Background worker plumbing.

use std::fs::File;
use std::io::Write;
use std::process::Child;
use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;

pub struct Job;

pub fn receive_job(receiver: &Receiver<Job>) -> Job {
    let job = receiver.recv().unwrap();
    job
}

pub fn wait_for_worker(handle: JoinHandle<()>) {
    let result = handle.join().unwrap();
    result
}

pub fn dispatch(sender: &Sender<Job>, job: Job) {
    let _ = sender.send(job);
}

pub fn process(job: Job) -> Result<(), String> {
    let _ = job;
    Ok(())
}

pub fn run_one(job: Job) {
    let _ = process(job);
}

pub fn decode_message(bytes: &[u8]) -> Message {
    let message: Message = serde_json::from_slice(bytes).unwrap_or_default();
    message
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct Message {
    pub id: u64,
}

pub fn create_output(output: &std::path::Path) -> File {
    let file = File::create(output).unwrap();
    file
}

pub fn handle(job: Job) -> Result<(), String> {
    let _ = job;
    Err("failed".into())
}

pub fn run_batch(jobs: Vec<Job>) {
    for job in jobs {
        if let Err(_) = handle(job) {}
    }
}

pub fn ping_listener(sender: &Sender<()>) {
    // A live listener is an optimisation; the worker polls regardless.
    let _ = sender.send(());
}

pub fn stop_child(child: &mut Child) {
    // The child may already have exited after the timeout.
    let _ = child.kill();
}

pub fn flush_metrics(metrics: &mut dyn Write) {
    if let Err(error) = writeln!(metrics, "flush") {
        log::debug!("metrics flush skipped: {error}");
    }
}