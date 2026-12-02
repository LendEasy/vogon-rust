//! The Rust metrics crate writes what the Python reference writes
//! (`tools/export_metrics_cases.py` recorded the Python encoder's answers in `python_cases.json`),
//! and the writer lays the files out where the application's dashboard reads them.
use serde_json::Value;
use std::sync::Arc;
use vogon_metrics::{CallMetrics, MetricsLog, Row, hour_key, otel};

fn cases() -> Value {
    serde_json::from_str(include_str!("python_cases.json")).expect("python_cases.json parses")
}

fn rows(cases: &Value) -> Vec<Row> {
    cases["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| Row {
            ts_ms: row["ts_ms"].as_u64().unwrap(),
            metric: row["metric"].as_str().unwrap().into(),
            workflow_id: row["workflow_id"].as_str().unwrap().into(),
            value: row["value"].as_f64().unwrap(),
            tags: row["tags"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
                .collect(),
        })
        .collect()
}

#[test]
fn a_line_is_the_python_encoders_line() {
    let all = cases();
    let namespace = all["namespace"].as_str().unwrap();
    let pid = all["pid"].as_u64().unwrap() as u32;
    let ours = otel::encode_request(&rows(&all), vogon_metrics::SERVICE, namespace, pid);
    assert_eq!(
        ours, all["request"],
        "the OTLP request differs from the Python reference's"
    );
}

#[test]
fn the_hour_partition_is_pythons() {
    for case in cases()["hours"].as_array().unwrap() {
        assert_eq!(
            hour_key(case["ts_ms"].as_u64().unwrap()),
            case["hour"].as_str().unwrap(),
            "{case}"
        );
    }
}

#[test]
fn a_calls_figures_land_in_its_scope_under_this_process() {
    let dir = std::env::temp_dir().join(format!("vogon-metrics-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let log = Arc::new(MetricsLog::open(dir.to_str().unwrap(), "vogon"));
    let call = CallMetrics::new(log.clone(), "acme/collections", "call-7");
    call.response_latency("", 1840.0);
    call.tts_first_chunk(92.5);
    call.front_first_chunk(310.0);
    log.flush();
    let folder = dir.join("metrics").join("acme").join("collections");
    let files: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let name = files[0].file_name().unwrap().to_str().unwrap().to_string();
    assert!(
        name.ends_with(&format!(".voice-gateway.{}.otlp.jsonl", std::process::id())),
        "{name}"
    );
    let metrics: Vec<Value> = std::fs::read_to_string(&files[0])
        .unwrap()
        .lines()
        .flat_map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            line["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
                .as_array()
                .unwrap()
                .clone()
        })
        .collect();
    let names: Vec<_> = metrics
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "vogon.response.duration",
            "vogon.tts.first_chunk.duration",
            "vogon.front.first_chunk.duration"
        ]
    );
    let wait = &metrics[0]["histogram"]["dataPoints"][0];
    assert_eq!(wait["sum"], 1.84);
    assert_eq!(
        wait["attributes"][1],
        serde_json::json!({"key": "vogon.agent.id", "value": {"stringValue": "unknown"}})
    );
    let _ = std::fs::remove_dir_all(&dir);
}
