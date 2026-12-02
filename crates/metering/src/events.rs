//! Metering events: one record per metered quantity, in one format, appended to one file.
//!
//! A port of the Python gateway's `vogon/gateway/metering/events.py`, the reference for the
//! format: CloudEvents 1.0 in the JSON event format, one event per line, with the measurement in
//! `data`. An event records what was USED, never what it cost: the application's billing worker
//! prices a call's events after it ends. See `README.md` beside this crate for every key. The JSON
//! Schema (`metering_event.v2.schema.json`) is the same file the Python services ship.
use serde_json::{Map, Number, Value, json};

pub const SPEC_VERSION: &str = "1.0";
pub const DATA_CONTENT_TYPE: &str = "application/json";
pub const METERING_SCHEMA: &str = "metering_event.v2.schema.json";
/// The JSON Schema of the format, identical to the Python services' copies.
pub const SCHEMA: &str = include_str!("../metering_event.v2.schema.json");
pub const TYPE_PREFIX: &str = "metering.";

pub const LLM: &str = "llm";
pub const STT: &str = "stt";
pub const TTS: &str = "tts";
pub const TELEPHONY: &str = "telephony";
pub const MESSAGING: &str = "messaging";
pub const SERVICES: [&str; 5] = [LLM, STT, TTS, TELEPHONY, MESSAGING];

pub const LIVE: &str = "live";
pub const POST_CALL: &str = "post_call";

pub const SECONDS: &str = "s";
pub const TOKENS: &str = "{token}";
pub const CHARACTERS: &str = "{character}";
pub const SEGMENTS: &str = "{segment}";

/// The one unit each class measures in.
pub fn unit_of(service: &str) -> Option<&'static str> {
    match service {
        LLM => Some(TOKENS),
        STT | TELEPHONY => Some(SECONDS),
        TTS => Some(CHARACTERS),
        MESSAGING => Some(SEGMENTS),
        _ => None,
    }
}

pub const DATA_FIELDS: [&str; 15] = [
    "session_id",
    "customer_id",
    "workflow_id",
    "phase",
    "service",
    "provider",
    "item",
    "task",
    "start_time",
    "end_time",
    "duration_ms",
    "quantity",
    "unit",
    "tokens",
    "provider_reported_cost_usd",
];

/// An event that does not meet the format: a bug in the code that measured it.
#[derive(Debug, Clone, PartialEq)]
pub struct MeteringEventError(pub String);
impl std::fmt::Display for MeteringEventError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for MeteringEventError {}

/// Python's `round(x, digits)`: the exact binary value, ties to even.
pub fn round_to(value: f64, digits: usize) -> f64 {
    format!("{value:.digits$}").parse().unwrap_or(value)
}

/// RFC 3339 in UTC with milliseconds and a `Z`, exactly as Python's
/// `datetime.fromtimestamp(t, timezone.utc).isoformat(timespec="milliseconds")` writes it:
/// the fraction rounded (ties to even) to microseconds, then truncated to milliseconds.
pub fn rfc3339(epoch_seconds: f64) -> String {
    let mut whole = epoch_seconds.trunc();
    let mut micros = ((epoch_seconds - whole) * 1e6).round_ties_even() as i64;
    if micros >= 1_000_000 {
        whole += 1.0;
        micros -= 1_000_000;
    } else if micros < 0 {
        whole -= 1.0;
        micros += 1_000_000;
    }
    let seconds = whole as i64;
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Civil date from a day count (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60,
        micros / 1000
    )
}

/// A quantity as the Python services write it: whole counts (tokens, characters) as integers,
/// measured seconds as floats.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Quantity {
    Count(u64),
    Seconds(f64),
}
impl Quantity {
    fn json(self) -> Value {
        match self {
            Quantity::Count(n) => Value::Number(n.into()),
            Quantity::Seconds(s) => Number::from_f64(s)
                .map(Value::Number)
                .unwrap_or(Value::Null),
        }
    }
}

/// The token split of a model-call event; `cached_input` is part of `input`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub cached_input: u64,
    pub output: u64,
}

/// Everything one event says. `start` / `end` are wall-clock epoch seconds.
#[derive(Debug, Clone)]
pub struct Usage<'a> {
    pub source: &'a str,
    pub service: &'a str,
    pub session_id: &'a str,
    pub customer_id: &'a str,
    pub workflow_id: &'a str,
    pub phase: &'a str,
    pub provider: &'a str,
    pub item: &'a str,
    pub task: &'a str,
    pub start: f64,
    pub end: f64,
    pub quantity: Quantity,
    pub tokens: Option<Tokens>,
    /// The cost the provider itself reported for this usage (OpenRouter), as measured.
    pub provider_reported_cost_usd: Option<f64>,
    pub event_id: Option<&'a str>,
}

/// One metering event. The unit is the class's: a caller cannot pick another.
pub fn usage_event(usage: &Usage<'_>) -> Result<Value, MeteringEventError> {
    let Some(unit) = unit_of(usage.service) else {
        return Err(MeteringEventError(format!(
            "unknown metered service {:?} (one of {SERVICES:?})",
            usage.service
        )));
    };
    let event_id = usage
        .event_id
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let end_time = rfc3339(usage.end);
    let duration_ms = ((usage.end - usage.start) * 1000.0).round_ties_even();
    let tokens = usage.tokens.map_or(
        Value::Null,
        |t| json!({"input": t.input, "cached_input": t.cached_input, "output": t.output}),
    );
    let event = json!({
        "specversion": SPEC_VERSION,
        "id": event_id,
        "source": usage.source,
        "type": format!("{TYPE_PREFIX}{}", usage.service),
        "subject": usage.customer_id,
        "time": end_time,
        "datacontenttype": DATA_CONTENT_TYPE,
        "dataschema": METERING_SCHEMA,
        "data": {
            "session_id": usage.session_id,
            "customer_id": usage.customer_id,
            "workflow_id": usage.workflow_id,
            "phase": usage.phase,
            "service": usage.service,
            "provider": usage.provider,
            "item": usage.item,
            "task": usage.task,
            "start_time": rfc3339(usage.start),
            "end_time": end_time,
            "duration_ms": if duration_ms.is_finite() { json!(duration_ms as i64) } else { Value::Null },
            "quantity": usage.quantity.json(),
            "unit": unit,
            "tokens": tokens,
            "provider_reported_cost_usd": usage
                .provider_reported_cost_usd
                .and_then(Number::from_f64)
                .map_or(Value::Null, Value::Number),
        },
    });
    validate(&event)?;
    Ok(event)
}

fn non_negative(data: &Map<String, Value>, key: &str) -> Result<(), MeteringEventError> {
    match data.get(key) {
        Some(Value::Number(n)) if n.as_f64().is_some_and(|v| v.is_finite() && v >= 0.0) => Ok(()),
        other => Err(MeteringEventError(format!(
            "metering event {key} must be a finite number >= 0, got {other:?}"
        ))),
    }
}

/// Reject an event that does not meet the format (the rules of the Python `validate`, which the
/// JSON Schema also states).
pub fn validate(event: &Value) -> Result<(), MeteringEventError> {
    let err = |message: String| Err(MeteringEventError(message));
    for key in [
        "specversion",
        "id",
        "source",
        "type",
        "subject",
        "time",
        "datacontenttype",
        "dataschema",
        "data",
    ] {
        if event.get(key).is_none() {
            return err(format!("metering event without {key:?}"));
        }
    }
    let Some(data) = event["data"].as_object() else {
        return err("metering event data is not an object".into());
    };
    let missing: Vec<&str> = DATA_FIELDS
        .iter()
        .copied()
        .filter(|key| !data.contains_key(*key))
        .collect();
    if !missing.is_empty() {
        return err(format!("metering event data without {missing:?}"));
    }
    let string = |value: &Value| value.as_str().unwrap_or("").to_string();
    if event["specversion"] != SPEC_VERSION
        || string(&event["id"]).is_empty()
        || string(&event["source"]).is_empty()
    {
        return err("metering event envelope incomplete (specversion / id / source)".into());
    }
    let service = string(&data["service"]);
    if !SERVICES.contains(&service.as_str())
        || string(&event["type"]) != format!("{TYPE_PREFIX}{service}")
    {
        return err(format!(
            "metering event type {:?} does not match service {service:?}",
            event["type"]
        ));
    }
    let phase = string(&data["phase"]);
    if phase != LIVE && phase != POST_CALL {
        return err(format!(
            "metering event phase {phase:?} (one of live, post_call)"
        ));
    }
    let unit = unit_of(&service).unwrap_or("");
    if string(&data["unit"]) != unit {
        return err(format!(
            "{service} is measured in {unit:?}, not {:?}",
            data["unit"]
        ));
    }
    if string(&data["session_id"]).is_empty() {
        return err("metering event without a session".into());
    }
    if string(&data["provider"]).is_empty() || string(&data["item"]).is_empty() {
        return err("metering event without a provider or an item".into());
    }
    if event["subject"] != data["customer_id"] {
        return err("metering event subject is not its customer".into());
    }
    for key in ["quantity", "duration_ms"] {
        non_negative(data, key)?;
    }
    if string(&data["end_time"]) < string(&data["start_time"]) {
        return err("metering event ends before it starts".into());
    }
    let tokens = &data["tokens"];
    if tokens.is_null() != (service != LLM) {
        return err("tokens is the llm events' split, and only theirs".into());
    }
    if let Some(split) = tokens.as_object() {
        let mut keys: Vec<&str> = split.keys().map(String::as_str).collect();
        keys.sort_unstable();
        if keys != ["cached_input", "input", "output"] {
            return err(format!(
                "tokens split must be input / cached_input / output, got {keys:?}"
            ));
        }
        let total = split["input"].as_u64().unwrap_or(0) + split["output"].as_u64().unwrap_or(0);
        if data["quantity"].as_u64() != Some(total) {
            return err("an llm event's quantity is its input + output tokens".into());
        }
    }
    let reported = &data["provider_reported_cost_usd"];
    if !reported.is_null() && !reported.as_f64().is_some_and(|v| v.is_finite() && v >= 0.0) {
        return err(format!(
            "provider_reported_cost_usd must be null or a finite number >= 0, got {reported}"
        ));
    }
    Ok(())
}
