//! Metering: what a call USES of the paid providers the gateway drives, written to the one
//! metering log. The gateway never prices usage: the application's billing worker prices a call's
//! events after the call ends, from the one rate card it keeps.
//!
//! A port of the Python gateway's `vogon/gateway/metering`, which is the reference:
//!
//! | file | role |
//! |---|---|
//! | `metering_event.v2.schema.json` | the event format as a JSON Schema (identical copy) |
//! | [`events`] | builds and validates one event (CloudEvents 1.0, JSON) |
//! | [`log`] | the writer of the one metering file |
//!
//! [`Meter`] is process-wide (the log); [`CallMeter`] is one call's: the session, the customer
//! and the call's metrics scope, with one helper per metered quantity.
pub mod events;
pub mod log;

pub use events::{LIVE, MeteringEventError, Quantity, Tokens, Usage, usage_event, validate};
pub use log::MeteringLog;

use std::{path::PathBuf, sync::Arc};

/// The gateway's `source` on every event it writes.
pub const SOURCE: &str = "voice-gateway";

/// The metering log path for these settings: `metering_log_path`, else
/// `{storage_base_path}/metering/metering.jsonl` (the Python services' default).
pub fn log_path(metering_log_path: &str, storage_base_path: &str) -> PathBuf {
    if metering_log_path.is_empty() {
        PathBuf::from(storage_base_path)
            .join("metering")
            .join("metering.jsonl")
    } else {
        PathBuf::from(metering_log_path)
    }
}

/// A call's metrics scope: `{tenant}/{route}`, or the tenant alone when the call has no route
/// (the Python gateway's `_metrics_label`).
pub fn scope(tenant: &str, route: &str) -> String {
    if route.is_empty() {
        tenant.to_string()
    } else {
        format!("{tenant}/{route}")
    }
}

/// The process's metering log.
pub struct Meter {
    pub log: MeteringLog,
}
impl Meter {
    /// Open the log (its file and folder are created on the first write).
    pub fn open(log: PathBuf) -> Self {
        Self {
            log: MeteringLog::open(log),
        }
    }
    /// One call's meter.
    pub fn call(
        self: &Arc<Self>,
        session_id: &str,
        customer_id: &str,
        workflow_id: &str,
    ) -> CallMeter {
        CallMeter {
            meter: self.clone(),
            session_id: session_id.into(),
            customer_id: customer_id.into(),
            workflow_id: workflow_id.into(),
        }
    }
}

/// Whom a metered quantity belongs to: the call (the turn service's call id too), the customer
/// (the tenant, which is the application's owner_id) and the call's metrics scope.
#[derive(Clone)]
pub struct CallMeter {
    pub meter: Arc<Meter>,
    pub session_id: String,
    pub customer_id: String,
    pub workflow_id: String,
}

/// One model call or a call's total of them, as measured.
#[derive(Debug, Clone, Default)]
pub struct ModelUsage {
    pub provider: String,
    pub model: String,
    pub tag: String,
    pub calls: u64,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    /// The cost the provider itself reported (OpenRouter), recorded as measured.
    pub provider_reported_cost_usd: Option<f64>,
}

impl CallMeter {
    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        service: &str,
        provider: &str,
        item: &str,
        task: &str,
        start: f64,
        end: f64,
        quantity: Quantity,
        tokens: Option<Tokens>,
        provider_reported_cost_usd: Option<f64>,
    ) -> Result<(), MeteringEventError> {
        let event = usage_event(&Usage {
            source: SOURCE,
            service,
            session_id: &self.session_id,
            customer_id: &self.customer_id,
            workflow_id: &self.workflow_id,
            phase: LIVE,
            provider,
            item,
            task,
            start,
            end,
            quantity,
            tokens,
            provider_reported_cost_usd,
            event_id: None,
        })?;
        self.meter.log.write(&event)
    }

    /// Speech-to-text: the seconds of audio streamed to the provider between `start` and `end`.
    pub fn stt(
        &self,
        provider: &str,
        model: &str,
        seconds: f64,
        start: f64,
        end: f64,
    ) -> Result<(), MeteringEventError> {
        let quantity = Quantity::Seconds(events::round_to(seconds, 3));
        self.write(
            events::STT,
            provider,
            model,
            "",
            start,
            end,
            quantity,
            None,
            None,
        )
    }

    /// Text-to-speech: the characters sent for synthesis with one voice (every request, retries
    /// included). Characters are Unicode code points, as Python's `len` counts them.
    pub fn tts(
        &self,
        provider: &str,
        voice: &str,
        characters: u64,
        start: f64,
        end: f64,
    ) -> Result<(), MeteringEventError> {
        let quantity = Quantity::Count(characters);
        self.write(
            events::TTS,
            provider,
            voice,
            "",
            start,
            end,
            quantity,
            None,
            None,
        )
    }

    /// A phone leg connected for `seconds`. The quantity is the seconds used; billing applies the
    /// provider's rounding (215 s used is billed as 240 s).
    pub fn telephony(
        &self,
        provider: &str,
        item: &str,
        seconds: f64,
        start: f64,
        end: f64,
    ) -> Result<(), MeteringEventError> {
        let quantity = Quantity::Seconds(events::round_to(seconds.max(0.0), 3));
        self.write(
            events::TELEPHONY,
            provider,
            item,
            "",
            start,
            end,
            quantity,
            None,
            None,
        )
    }

    /// Model calls the gateway made itself: one call (a Jev decision) or a call's total (the
    /// barge judge, the front model's generation) over `start`..`end`.
    pub fn model(
        &self,
        usage: &ModelUsage,
        start: f64,
        end: f64,
    ) -> Result<(), MeteringEventError> {
        let item = if usage.model.is_empty() {
            "unknown"
        } else {
            usage.model.as_str()
        };
        let tokens = Tokens {
            input: usage.input_tokens,
            cached_input: usage.cached_tokens,
            output: usage.output_tokens,
        };
        self.write(
            events::LLM,
            &usage.provider,
            item,
            &usage.tag,
            start,
            end,
            Quantity::Count(usage.input_tokens + usage.output_tokens),
            Some(tokens),
            usage.provider_reported_cost_usd,
        )
    }
}

/// A call's running total of one kind of model call (the barge judge, the front model's
/// generation), added to from any thread and written once when the call closes. A request cut
/// off by its timeout reports no usage, so it is not counted.
pub struct ModelTotals {
    total: std::sync::Mutex<ModelUsage>,
}
impl ModelTotals {
    pub fn new(provider: &str, model: &str, tag: &str) -> Arc<Self> {
        Arc::new(Self {
            total: std::sync::Mutex::new(ModelUsage {
                provider: provider.into(),
                model: model.into(),
                tag: tag.into(),
                ..ModelUsage::default()
            }),
        })
    }
    /// One answered call's tokens; `model` is the model that answered ("" keeps the configured one).
    pub fn add(&self, model: &str, input_tokens: u64, cached_tokens: u64, output_tokens: u64) {
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        if !model.is_empty() {
            total.model = model.into();
        }
        total.calls += 1;
        total.input_tokens += input_tokens;
        total.cached_tokens += cached_tokens;
        total.output_tokens += output_tokens;
    }
    pub fn snapshot(&self) -> ModelUsage {
        self.total.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Wall-clock seconds since the Unix epoch: the clock of every metering interval.
pub fn wall_clock() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
