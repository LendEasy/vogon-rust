//! Metrics: the call's latency figures, written in the OpenTelemetry format (OTLP/JSON, one
//! ExportMetricsServiceRequest per line) to the files the application's dashboard reads.
//!
//! A port of the Python gateway's `vogon/gateway/metrics` (`otel.py`, `sink.py`), which is the
//! reference: the same names, units, attributes and file layout,
//! `{storage_base_path}/metrics/{scope}/{YYYY-MM-DD-HH}.voice-gateway.{pid}.otlp.jsonl`, one file
//! per writing process. `tools/export_metrics_cases.py` records the Python encoder's answers in
//! `tests/python_cases.json`; `tests/parity.rs` replays them.
//!
//! [`MetricsLog`] is process-wide; [`CallMetrics`] is one call's: its scope (the metering
//! scope, `{tenant}/{route}`) and its call id, with one helper per figure the gateway measures.
pub mod otel;

use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
};
use vogon_observability::{Level, emit};

/// The gateway's `service.name`.
pub const SERVICE: &str = "voice-gateway";
/// Data points per OTLP line: a line stays small enough for any line-oriented reader.
pub const MAX_POINTS_PER_LINE: usize = 500;

/// One emitted observation under its legacy name: (time, metric, workflow label, value, tags).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub ts_ms: u64,
    pub metric: String,
    pub workflow_id: String,
    pub value: f64,
    pub tags: Vec<(String, String)>,
}

enum Command {
    Rows(Vec<Row>),
    Flush(mpsc::Sender<()>),
}

/// The writer of this process's metrics files. Cheap to share behind an `Arc`; callers never
/// block on file I/O.
pub struct MetricsLog {
    base: PathBuf,
    sender: Mutex<Option<mpsc::Sender<Command>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// The UTC hour a timestamp falls in, `YYYY-MM-DD-HH` (the files' partition).
pub fn hour_key(ts_ms: u64) -> String {
    let seconds = ts_ms / 1000;
    let (days, of_day) = (seconds / 86_400, seconds % 86_400);
    // civil-from-days (H. Hinnant), for days since 1970-01-01
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}-{:02}", of_day / 3600)
}

fn write_rows(
    base: &std::path::Path,
    namespace: &str,
    pid: u32,
    rows: Vec<Row>,
) -> std::io::Result<()> {
    let mut groups: BTreeMap<(String, String), Vec<Row>> = BTreeMap::new();
    for row in rows {
        groups
            .entry((row.workflow_id.clone(), hour_key(row.ts_ms)))
            .or_default()
            .push(row);
    }
    for ((label, hour), group) in groups {
        let path = base
            .join(&label)
            .join(format!("{hour}.{SERVICE}.{pid}.otlp.jsonl"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = String::new();
        for chunk in group.chunks(MAX_POINTS_PER_LINE) {
            text.push_str(&otel::encode_line(chunk, SERVICE, namespace, pid));
            text.push('\n');
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?
            .write_all(text.as_bytes())?;
    }
    Ok(())
}

impl MetricsLog {
    /// Start the writer thread for `{storage_base_path}/metrics`, writing names under `namespace`
    /// (the `metrics_namespace` setting). Files and folders are created on first write.
    pub fn open(storage_base_path: &str, namespace: &str) -> Self {
        let base = PathBuf::from(storage_base_path).join("metrics");
        let (sender, receiver) = mpsc::channel::<Command>();
        let (target, namespace, pid) = (base.clone(), namespace.to_string(), std::process::id());
        let thread = std::thread::Builder::new()
            .name("metrics-log".into())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        Command::Rows(mut rows) => {
                            // what is already queued goes in the same batch (fewer, fuller lines)
                            let mut pending = None;
                            while let Ok(next) = receiver.try_recv() {
                                match next {
                                    Command::Rows(more) => rows.extend(more),
                                    flush => {
                                        pending = Some(flush);
                                        break;
                                    }
                                }
                            }
                            if let Err(error) = write_rows(&target, &namespace, pid, rows) {
                                emit(
                                    Level::Error,
                                    "metrics",
                                    "metrics_write_failed",
                                    json!({"path": target.display().to_string(), "error": error.to_string()}),
                                );
                            }
                            if let Some(Command::Flush(done)) = pending {
                                let _ = done.send(());
                            }
                        }
                        Command::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .expect("spawn the metrics writer thread");
        Self {
            base,
            sender: Mutex::new(Some(sender)),
            thread: Mutex::new(Some(thread)),
        }
    }

    /// The folder the files are written under (`{storage_base_path}/metrics`).
    pub fn base(&self) -> &std::path::Path {
        &self.base
    }

    /// Queue one observation now. Never blocks; a closed log drops it (logged).
    pub fn emit(&self, metric: &str, workflow_id: &str, value: f64, tags: &[(&str, &str)]) {
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        self.write(vec![Row {
            ts_ms,
            metric: metric.into(),
            workflow_id: workflow_id.into(),
            value,
            tags: tags
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
        }]);
    }

    /// Queue rows as they are.
    pub fn write(&self, rows: Vec<Row>) {
        let sender = self.sender.lock().unwrap_or_else(|e| e.into_inner());
        if !sender
            .as_ref()
            .is_some_and(|s| s.send(Command::Rows(rows)).is_ok())
        {
            emit(Level::Warn, "metrics", "metrics_log_closed", json!({}));
        }
    }

    /// Wait until every row queued before this call is written (tests and shutdown).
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

    /// Drain the queue and join the writer; later rows are dropped.
    pub fn close(&self) {
        self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}
impl Drop for MetricsLog {
    fn drop(&mut self) {
        self.close();
    }
}

/// One call's metrics: the log, the call's scope (its workflow label) and its call id.
#[derive(Clone)]
pub struct CallMetrics {
    pub log: Arc<MetricsLog>,
    pub scope: String,
    pub call_id: String,
}
impl CallMetrics {
    pub fn new(log: Arc<MetricsLog>, scope: &str, call_id: &str) -> Self {
        Self {
            log,
            scope: scope.into(),
            call_id: call_id.into(),
        }
    }
    /// The caller's wait: they stopped speaking -> the reply's first audio out (milliseconds).
    pub fn response_latency(&self, agent_id: &str, ms: f64) {
        let agent = if agent_id.is_empty() {
            "unknown"
        } else {
            agent_id
        };
        self.log.emit(
            "response_latency_ms",
            &self.scope,
            ms,
            &[("agent_id", agent), ("instance_id", &self.call_id)],
        );
    }
    /// A reply's text sent -> its first synthesized audio (milliseconds).
    pub fn tts_first_chunk(&self, ms: f64) {
        self.log.emit(
            "tts_first_chunk_ms",
            &self.scope,
            ms,
            &[("instance_id", &self.call_id)],
        );
    }
    /// A front-model line's first audio (milliseconds): not the reply, so not the caller's wait.
    pub fn front_first_chunk(&self, ms: f64) {
        self.log.emit(
            "front_first_chunk_ms",
            &self.scope,
            ms,
            &[("instance_id", &self.call_id)],
        );
    }
}
