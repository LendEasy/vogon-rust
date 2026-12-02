//! The OTLP/JSON encoding (proto3 JSON mapping): lowerCamelCase keys; 64-bit integers
//! (`timeUnixNano`, `count`, `bucketCounts`) as strings; enums as integers. Every data point is
//! one observation with DELTA temporality. Durations are histograms in SECONDS; model calls use
//! the GenAI semantic-convention names; everything else of ours sits under `<namespace>.`.
//! Callers keep the legacy emit names (`response_latency_ms` ...); this module maps them, exactly
//! as the Python reference (`vogon/gateway/metrics/otel.py`) does.
use crate::Row;
use serde_json::{Map, Value, json};

/// OpenTelemetry's default explicit bounds for a duration histogram in seconds.
pub const DURATION_BOUNDS_SECONDS: [f64; 14] = [
    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];
const DELTA: u64 = 1;
const MS: f64 = 0.001;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Histogram,
    Sum,
    Gauge,
}

/// How one legacy emit name is written. `name` is relative to the namespace when `ours`.
pub struct Spec {
    pub name: &'static str,
    pub ours: bool,
    pub unit: &'static str,
    pub kind: Kind,
    pub scale: f64,
    pub attributes: &'static [(&'static str, &'static str)],
}

const fn spec(name: &'static str, ours: bool, unit: &'static str, kind: Kind, scale: f64) -> Spec {
    Spec {
        name,
        ours,
        unit,
        kind,
        scale,
        attributes: &[],
    }
}
const INPUT: &[(&str, &str)] = &[("gen_ai.token.type", "input")];
const OUTPUT: &[(&str, &str)] = &[("gen_ai.token.type", "output")];

/// The Python reference's table, in its order.
pub const METRICS: &[(&str, Spec)] = &[
    (
        "response_latency_ms",
        spec("response.duration", true, "s", Kind::Histogram, MS),
    ),
    (
        "tts_first_chunk_ms",
        spec("tts.first_chunk.duration", true, "s", Kind::Histogram, MS),
    ),
    (
        "tts_stream_duration_ms",
        spec("tts.stream.duration", true, "s", Kind::Histogram, MS),
    ),
    (
        "front_first_chunk_ms",
        spec("front.first_chunk.duration", true, "s", Kind::Histogram, MS),
    ),
    (
        "stt_to_planner_ms",
        spec(
            "pipeline.stt_to_planner.duration",
            true,
            "s",
            Kind::Histogram,
            MS,
        ),
    ),
    (
        "planner_to_agent_ms",
        spec(
            "pipeline.planner_to_agent.duration",
            true,
            "s",
            Kind::Histogram,
            MS,
        ),
    ),
    (
        "agent_handle_ms",
        spec("agent.handle.duration", true, "s", Kind::Histogram, MS),
    ),
    (
        "decision_latency_ms",
        spec("decision.duration", true, "s", Kind::Histogram, MS),
    ),
    (
        "llm_latency_ms",
        spec(
            "gen_ai.client.operation.duration",
            false,
            "s",
            Kind::Histogram,
            MS,
        ),
    ),
    (
        "llm_input_tokens",
        Spec {
            attributes: INPUT,
            ..spec(
                "gen_ai.client.token.usage",
                false,
                "{token}",
                Kind::Histogram,
                1.0,
            )
        },
    ),
    (
        "llm_output_tokens",
        Spec {
            attributes: OUTPUT,
            ..spec(
                "gen_ai.client.token.usage",
                false,
                "{token}",
                Kind::Histogram,
                1.0,
            )
        },
    ),
    (
        "llm_cached_tokens",
        spec(
            "gen_ai.client.token.cached",
            true,
            "{token}",
            Kind::Histogram,
            1.0,
        ),
    ),
    (
        "llm_cost_usd",
        spec("gen_ai.client.cost", true, "{USD}", Kind::Sum, 1.0),
    ),
    (
        "llm_calls_total",
        spec("gen_ai.client.calls", true, "{call}", Kind::Sum, 1.0),
    ),
    (
        "llm_tokens_total_input",
        Spec {
            attributes: INPUT,
            ..spec("gen_ai.client.tokens", true, "{token}", Kind::Sum, 1.0)
        },
    ),
    (
        "llm_tokens_total_output",
        Spec {
            attributes: OUTPUT,
            ..spec("gen_ai.client.tokens", true, "{token}", Kind::Sum, 1.0)
        },
    ),
    (
        "llm_cost_total_usd",
        spec("gen_ai.client.cost.total", true, "{USD}", Kind::Sum, 1.0),
    ),
    (
        "decision_outcome",
        spec("decision.outcomes", true, "{answer}", Kind::Sum, 1.0),
    ),
    (
        "call_completed",
        spec("call.completed", true, "{call}", Kind::Sum, 1.0),
    ),
    (
        "call_duration_sec",
        spec("call.duration", true, "s", Kind::Histogram, 1.0),
    ),
    (
        "call_turn_count",
        spec("call.turns", true, "{turn}", Kind::Histogram, 1.0),
    ),
    (
        "error_count",
        spec("errors", true, "{error}", Kind::Sum, 1.0),
    ),
    (
        "call_outcome",
        spec("call.outcome", true, "{call}", Kind::Sum, 1.0),
    ),
    (
        "qualification_outcome",
        spec("qualification.outcome", true, "{call}", Kind::Sum, 1.0),
    ),
    (
        "payment_outcome",
        spec("payment.outcome", true, "{call}", Kind::Sum, 1.0),
    ),
    (
        "field_reask_count",
        spec("field.reasks", true, "{reask}", Kind::Sum, 1.0),
    ),
    (
        "barge_in_event",
        spec("barge_in.rms", true, "1", Kind::Histogram, 1.0),
    ),
];

/// Legacy tag key -> attribute key; `true` when it sits under the namespace.
const ATTRIBUTES: &[(&str, &str, bool)] = &[
    ("instance_id", "call.id", true),
    ("agent_id", "agent.id", true),
    ("call_type", "llm.tag", true),
    ("pricing", "gen_ai.pricing", true),
    ("end_reason", "call.end_reason", true),
    ("outcome", "outcome", true),
    ("error_type", "error.type", false),
    ("field_name", "field.name", true),
    ("chain_depth", "chain.depth", true),
    ("model", "gen_ai.request.model", false),
    ("system", "gen_ai.system", false),
    ("decision", "decision", true),
    ("decider", "decider", true),
    ("status", "status", true),
    ("result", "decision.result", true),
    ("question", "decision.question", true),
    ("answer", "decision.answer", true),
    ("task", "task", true),
    ("task_kind", "task.kind", true),
];

fn under(namespace: &str, name: &str, ours: bool) -> String {
    if ours {
        format!("{namespace}.{name}")
    } else {
        name.to_string()
    }
}

/// The OpenTelemetry name, unit, instrument, scale and fixed attributes of a legacy name; an
/// unknown name is a gauge under the namespace.
fn resolve(
    namespace: &str,
    metric: &str,
) -> (
    String,
    &'static str,
    Kind,
    f64,
    &'static [(&'static str, &'static str)],
) {
    match METRICS.iter().find(|(legacy, _)| *legacy == metric) {
        Some((_, s)) => (
            under(namespace, s.name, s.ours),
            s.unit,
            s.kind,
            s.scale,
            s.attributes,
        ),
        None => (format!("{namespace}.{metric}"), "1", Kind::Gauge, 1.0, &[]),
    }
}

fn attribute_key(namespace: &str, key: &str) -> String {
    match ATTRIBUTES.iter().find(|(legacy, _, _)| *legacy == key) {
        Some((_, name, ours)) => under(namespace, name, *ours),
        None => format!("{namespace}.{key}"),
    }
}

fn string_attribute(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

fn data_point(kind: Kind, unit: &str, ts_ms: u64, scaled: f64, attributes: Vec<Value>) -> Value {
    let nanos = (u128::from(ts_ms) * 1_000_000).to_string();
    let mut point = Map::new();
    point.insert("attributes".into(), Value::Array(attributes));
    point.insert("startTimeUnixNano".into(), json!(nanos));
    point.insert("timeUnixNano".into(), json!(nanos));
    if kind == Kind::Histogram {
        let bounds: &[f64] = if unit == "s" {
            &DURATION_BOUNDS_SECONDS
        } else {
            &[]
        };
        let mut buckets = vec!["0".to_string(); bounds.len() + 1];
        let index = bounds
            .iter()
            .position(|bound| scaled <= *bound)
            .unwrap_or(bounds.len());
        buckets[index] = "1".into();
        point.insert("count".into(), json!("1"));
        point.insert("sum".into(), json!(scaled));
        point.insert("min".into(), json!(scaled));
        point.insert("max".into(), json!(scaled));
        point.insert("explicitBounds".into(), json!(bounds));
        point.insert("bucketCounts".into(), json!(buckets));
    } else {
        point.insert("asDouble".into(), json!(scaled));
    }
    Value::Object(point)
}

/// An instrument's identity (name, unit, kind) and its JSON body, in first-seen order.
type Instruments<'a> = Vec<((String, &'a str, Kind), Map<String, Value>)>;

/// One ExportMetricsServiceRequest for `rows`, grouped by OpenTelemetry metric name.
pub fn encode_request(rows: &[Row], service: &str, namespace: &str, pid: u32) -> Value {
    let workflow_attribute = format!("{namespace}.workflow.id");
    let mut metrics: Instruments = Vec::new();
    for row in rows {
        let (name, unit, kind, scale, fixed) = resolve(namespace, &row.metric);
        let mut attributes = vec![string_attribute(&workflow_attribute, &row.workflow_id)];
        attributes.extend(fixed.iter().map(|(k, v)| string_attribute(k, v)));
        attributes.extend(
            row.tags
                .iter()
                .map(|(k, v)| string_attribute(&attribute_key(namespace, k), v)),
        );
        let key = (name.clone(), unit, kind);
        let position = match metrics.iter().position(|(k, _)| *k == key) {
            Some(position) => position,
            None => {
                let mut entry = Map::new();
                entry.insert("name".into(), json!(name));
                entry.insert("unit".into(), json!(unit));
                let body = match kind {
                    Kind::Histogram => (
                        "histogram",
                        json!({"dataPoints": [], "aggregationTemporality": DELTA}),
                    ),
                    Kind::Sum => (
                        "sum",
                        json!({"dataPoints": [], "aggregationTemporality": DELTA, "isMonotonic": true}),
                    ),
                    Kind::Gauge => ("gauge", json!({"dataPoints": []})),
                };
                entry.insert(body.0.into(), body.1);
                metrics.push((key, entry));
                metrics.len() - 1
            }
        };
        let entry = &mut metrics[position].1;
        let body = entry
            .values_mut()
            .find(|v| v.get("dataPoints").is_some())
            .expect("an instrument body");
        body["dataPoints"]
            .as_array_mut()
            .expect("dataPoints")
            .push(data_point(
                kind,
                unit,
                row.ts_ms,
                row.value * scale,
                attributes,
            ));
    }
    json!({"resourceMetrics": [{
        "resource": {"attributes": [
            string_attribute("service.name", service),
            string_attribute("service.namespace", namespace),
            {"key": "process.pid", "value": {"intValue": pid.to_string()}},
        ]},
        "scopeMetrics": [{
            "scope": {"name": format!("{namespace}.metrics"), "version": "1"},
            "metrics": metrics.into_iter().map(|(_, entry)| Value::Object(entry)).collect::<Vec<_>>(),
        }],
    }]})
}

/// `encode_request` as one compact line.
pub fn encode_line(rows: &[Row], service: &str, namespace: &str, pid: u32) -> String {
    encode_request(rows, service, namespace, pid).to_string()
}
