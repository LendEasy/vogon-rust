//! The one metering log: every event appended as one complete line to one file.
//!
//! Callers never block on file I/O: `write` validates the event and hands its line to a writer
//! thread, so a Tokio task, a provider actor or a synchronous trace hook can all record usage.
//! The thread appends each line with a single `write` on an `O_APPEND` descriptor, which the
//! kernel serializes on a local file system, so lines from this process and from the Python
//! turn service and worker sharing the same file never interleave. A short or failed write is
//! logged as an error. `close` drains what is queued and joins the thread; lines still queued
//! when the process is killed are lost.
use crate::events::{MeteringEventError, validate};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    thread::JoinHandle,
};
use vogon_observability::{Level, emit};

enum Command {
    Line(Vec<u8>),
    Flush(mpsc::Sender<()>),
}

/// The writer of one metering file. Cheap to share behind an `Arc`.
pub struct MeteringLog {
    path: PathBuf,
    sender: Mutex<Option<mpsc::Sender<Command>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn append(path: &Path, line: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let written = file.write(line)?;
    if written != line.len() {
        return Err(std::io::Error::other(format!(
            "short write ({written} of {} bytes)",
            line.len()
        )));
    }
    Ok(())
}

impl MeteringLog {
    /// Start the writer thread for `path` (the file and its folder are created on first write).
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let (sender, receiver) = mpsc::channel::<Command>();
        let target = path.clone();
        let thread = std::thread::Builder::new()
            .name("metering-log".into())
            .spawn(move || {
                for command in receiver {
                    match command {
                        Command::Line(line) => {
                            if let Err(error) = append(&target, &line) {
                                emit(
                                    Level::Error,
                                    "metering",
                                    "metering_write_failed",
                                    json!({"path": target.display().to_string(), "error": error.to_string()}),
                                );
                            }
                        }
                        Command::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .expect("spawn the metering writer thread");
        Self {
            path,
            sender: Mutex::new(Some(sender)),
            thread: Mutex::new(Some(thread)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Validate `event` and queue its line. A malformed event is refused (the measuring code's
    /// bug); a log already closed reports `metering_log_closed`.
    pub fn write(&self, event: &Value) -> Result<(), MeteringEventError> {
        validate(event)?;
        let mut line = serde_json::to_vec(event)
            .map_err(|e| MeteringEventError(format!("unserializable metering event: {e}")))?;
        line.push(b'\n');
        let sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        match sender.as_ref() {
            Some(sender) if sender.send(Command::Line(line)).is_ok() => Ok(()),
            _ => Err(MeteringEventError("metering_log_closed".into())),
        }
    }

    /// Wait until every line queued before this call is written (tests and shutdown).
    pub fn flush(&self) {
        let (done, wait) = mpsc::channel();
        let queued = {
            let sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
            sender
                .as_ref()
                .is_some_and(|s| s.send(Command::Flush(done)).is_ok())
        };
        if queued {
            let _ = wait.recv();
        }
    }

    /// Drain the queue and join the writer; later writes are refused.
    pub fn close(&self) {
        self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}
impl Drop for MeteringLog {
    fn drop(&mut self) {
        self.close();
    }
}

/// Every event in a metering file, in the order written (tests and reports).
pub fn read(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        })
        .unwrap_or_default()
}
