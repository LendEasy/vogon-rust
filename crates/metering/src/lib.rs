//! Metering: what a call spends at the paid providers the gateway drives, priced from the rate
//! card and written to the one metering log.
//!
//! A port of the Python gateway's `vogon/gateway/metering`, which is the reference:
//!
//! | file | role |
//! |---|---|
//! | `rate_cards.yaml` | the rate card, versioned (identical to the Python services' copies) |
//! | `metering_event.v1.schema.json` | the event format as a JSON Schema (identical copy) |
//! | [`rate_card`] | loads the card and prices one quantity |
//! | [`events`] | builds and validates one event (CloudEvents 1.0, JSON) |
//! | [`log`] | the writer of the one metering file |
//!
//! [`Meter`] is process-wide (the card and the log); [`CallMeter`] is one call's: the session,
//! the customer billed and the call's metrics scope, with one helper per metered quantity.
//! Nothing is priced at a default: a quantity the card cannot price is written at cost 0,
//! tagged `unpriced`, and logged as an error.
pub mod events;
pub mod log;
pub mod rate_card;

pub use events::{LIVE, MeteringEventError, Quantity, Tokens, Usage, usage_event, validate};
pub use log::MeteringLog;
pub use rate_card::{Price, RateCard, RateCardError};

use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use vogon_observability::{Level, emit};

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

/// The process's rate card and metering log.
pub struct Meter {
    pub card: RateCard,
    pub log: MeteringLog,
}
impl Meter {
    /// Load the card (`rate_cards_path`, empty for the packaged one) and open the log. A missing
    /// or malformed card is an error: the gateway must not price calls at a default.
    pub fn open(rate_cards_path: &str, log: PathBuf) -> Result<Self, RateCardError> {
        let card = RateCard::load(rate_cards_path)?;
        Ok(Self {
            card,
            log: MeteringLog::open(log),
        })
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
/// billed (the tenant, which is the application's owner_id) and the call's metrics scope.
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
    /// The cost the provider reported (OpenRouter), used by an `api` entry.
    pub reported_cost: Option<f64>,
}

impl CallMeter {
    pub fn card(&self) -> &RateCard {
        &self.meter.card
    }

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
        billed_quantity: Option<Quantity>,
        tokens: Option<Tokens>,
        price: Price,
    ) -> Result<Price, MeteringEventError> {
        if price.unpriced() {
            emit(
                Level::Error,
                "metering",
                "unpriced_usage",
                json!({"call_id": self.session_id, "service": service, "provider": provider,
                       "item": item, "rate_card": price.version}),
            );
        }
        let event = usage_event(
            &Usage {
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
                billed_quantity,
                tokens,
                event_id: None,
            },
            &price,
        )?;
        self.meter.log.write(&event)?;
        Ok(price)
    }

    /// Speech-to-text: the seconds of audio streamed to the provider between `start` and `end`.
    pub fn stt(
        &self,
        provider: &str,
        model: &str,
        seconds: f64,
        start: f64,
        end: f64,
    ) -> Result<Price, MeteringEventError> {
        let price = self.card().audio_seconds(provider, model, seconds);
        self.write(
            events::STT,
            provider,
            model,
            "",
            start,
            end,
            Quantity::Seconds(events::round_to(seconds, 3)),
            None,
            None,
            price,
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
    ) -> Result<Price, MeteringEventError> {
        let price = self.card().characters(provider, voice, characters);
        self.write(
            events::TTS,
            provider,
            voice,
            "",
            start,
            end,
            Quantity::Count(characters),
            None,
            None,
            price,
        )
    }

    /// A phone leg connected for `seconds`; billed_quantity is the seconds the provider bills
    /// (rounded up to its increment: 215 s used, 240 s billed).
    pub fn telephony(
        &self,
        provider: &str,
        item: &str,
        seconds: f64,
        start: f64,
        end: f64,
    ) -> Result<Price, MeteringEventError> {
        let seconds = seconds.max(0.0);
        let price = self.card().telephony(provider, item, seconds);
        let billed = events::round_to(self.card().billed_minutes(provider, seconds) * 60.0, 3);
        self.write(
            events::TELEPHONY,
            provider,
            item,
            "",
            start,
            end,
            Quantity::Seconds(events::round_to(seconds, 3)),
            Some(Quantity::Seconds(billed)),
            None,
            price,
        )
    }

    /// Model calls the gateway made itself: one call (a Jev decision) or a call's total (the
    /// barge judge, the front model's generation) over `start`..`end`.
    pub fn model(
        &self,
        usage: &ModelUsage,
        start: f64,
        end: f64,
    ) -> Result<Price, MeteringEventError> {
        let price = self.card().tokens(
            &usage.provider,
            &usage.model,
            usage.input_tokens,
            usage.cached_tokens,
            usage.output_tokens,
            usage.reported_cost,
        );
        let item = if usage.model.is_empty() {
            "unknown"
        } else {
            usage.model.as_str()
        };
        self.write(
            events::LLM,
            &usage.provider,
            item,
            &usage.tag,
            start,
            end,
            Quantity::Count(usage.input_tokens + usage.output_tokens),
            None,
            Some(Tokens {
                input: usage.input_tokens,
                cached_input: usage.cached_tokens,
                output: usage.output_tokens,
            }),
            price,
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
