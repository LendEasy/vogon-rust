//! The provider price list (`rate_cards.yaml`) and the price of one metered quantity.
//!
//! A port of the Python gateway's `vogon/gateway/metering/rate_card.py`, which is the reference:
//! the same file, the same matching (an entry names exactly one of `id`, `prefix` or `contains`;
//! the first match wins), the same bases and the same checks at load. Nothing is ever priced at a
//! default rate: a model or voice with no entry is `unpriced` (cost 0) and the caller logs it.
use serde_json::Value;
use std::path::Path;

pub const RATE_CARD: &str = "rate_card";
pub const ESTIMATE: &str = "rate_card_estimate";
pub const API: &str = "api";
pub const DEDICATED: &str = "dedicated";
pub const SELF_HOSTED: &str = "self_hosted";
pub const UNPRICED: &str = "unpriced";

/// The card checked in beside this crate, identical to the Python services' copies.
pub const PACKAGED: &str = include_str!("../rate_cards.yaml");

fn basis(name: &str) -> Option<&'static str> {
    match name {
        "list" => Some(RATE_CARD),
        "estimate" => Some(ESTIMATE),
        "api" => Some(API),
        "dedicated" => Some(DEDICATED),
        "self_hosted" => Some(SELF_HOSTED),
        _ => None,
    }
}
fn priced(pricing: &str) -> bool {
    pricing == RATE_CARD || pricing == ESTIMATE
}

/// A malformed card, refused at load so a bad file stops the service instead of mispricing calls.
#[derive(Debug, Clone, PartialEq)]
pub struct RateCardError(pub String);
impl std::fmt::Display for RateCardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for RateCardError {}

/// What a quantity cost, how that was arrived at, and the card version it was priced at.
#[derive(Debug, Clone, PartialEq)]
pub struct Price {
    pub cost_usd: f64,
    pub pricing: &'static str,
    pub version: String,
    /// The id or prefix that matched ("" when none did).
    pub entry: String,
}
impl Price {
    pub fn unpriced(&self) -> bool {
        self.pricing == UNPRICED
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Match {
    Id,
    Prefix,
    Contains,
}
#[derive(Debug, Clone)]
struct Entry {
    matcher: Match,
    pattern: String,
    pricing: &'static str,
    rates: Vec<(String, f64)>,
}
impl Entry {
    fn matches(&self, name: &str) -> bool {
        match self.matcher {
            Match::Id => name == self.pattern,
            Match::Prefix => name.starts_with(&self.pattern),
            Match::Contains => name.contains(&self.pattern),
        }
    }
    fn key(&self) -> String {
        match self.matcher {
            Match::Id => self.pattern.clone(),
            Match::Prefix => format!("{}*", self.pattern),
            Match::Contains => format!("*{}*", self.pattern),
        }
    }
    fn rate(&self, name: &str) -> f64 {
        self.rates
            .iter()
            .find(|(rate, _)| rate == name)
            .map(|(_, value)| *value)
            .unwrap_or(0.0)
    }
}

const SECTIONS: [(&str, &[&str]); 3] = [
    (
        "llm",
        &["input_per_1m", "cached_input_per_1m", "output_per_1m"],
    ),
    ("speech_to_text", &["per_minute"]),
    ("text_to_speech", &["per_1k_characters"]),
];

#[derive(Debug, Clone)]
struct Telephony {
    increment: u64,
    items: Vec<(String, f64)>,
}

/// One section's providers, each with its entries in file order (the first match wins).
type Providers = Vec<(String, Vec<Entry>)>;

/// A loaded, validated rate card.
#[derive(Debug, Clone)]
pub struct RateCard {
    pub version: String,
    sections: Vec<(String, Providers)>,
    telephony: Vec<(String, Telephony)>,
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}
fn mapping(value: &Value) -> Vec<(String, Value)> {
    value
        .as_object()
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

impl RateCard {
    /// Validate a parsed card (the YAML as JSON values).
    pub fn from_value(data: &Value, path: &str) -> Result<Self, RateCardError> {
        if !data.is_object() {
            return Err(RateCardError(format!(
                "{path}: the rate card must be a mapping"
            )));
        }
        let version = text(&data["version"]);
        if version.is_empty() {
            return Err(RateCardError(format!(
                "{path}: the rate card has no version"
            )));
        }
        let mut sections = Vec::new();
        for (section, required) in SECTIONS {
            let mut providers = Vec::new();
            for (provider, body) in mapping(&data[section]) {
                let mut entries = Vec::new();
                for raw in body["models"].as_array().cloned().unwrap_or_default() {
                    entries.push(Self::entry(path, section, &provider, &raw, required)?);
                }
                providers.push((provider, entries));
            }
            sections.push((section.to_string(), providers));
        }
        let mut telephony = Vec::new();
        for (provider, body) in mapping(&data["telephony"]) {
            let increment = number(&body["billing_increment_seconds"]).unwrap_or(0.0) as i64;
            if increment <= 0 {
                return Err(RateCardError(format!(
                    "{path}: telephony.{provider} needs billing_increment_seconds"
                )));
            }
            let mut items = Vec::new();
            for (item, raw) in mapping(&body["items"]) {
                let Some(rate) = raw.get("per_minute").and_then(number) else {
                    return Err(RateCardError(format!(
                        "{path}: telephony.{provider}.{item} has no per_minute"
                    )));
                };
                items.push((item, rate));
            }
            telephony.push((
                provider,
                Telephony {
                    increment: increment as u64,
                    items,
                },
            ));
        }
        Ok(Self {
            version,
            sections,
            telephony,
        })
    }

    fn entry(
        path: &str,
        section: &str,
        provider: &str,
        raw: &Value,
        required: &[&str],
    ) -> Result<Entry, RateCardError> {
        let place = format!("{path}: {section}.{provider}");
        let named: Vec<(Match, &str)> = [
            (Match::Id, "id"),
            (Match::Prefix, "prefix"),
            (Match::Contains, "contains"),
        ]
        .into_iter()
        .filter(|(_, key)| raw.get(*key).is_some())
        .collect();
        if named.len() != 1 {
            return Err(RateCardError(format!(
                "{place}: each entry names exactly one of id, prefix or contains ({raw})"
            )));
        }
        let (matcher, key) = named[0];
        let basis_name = match &raw["basis"] {
            Value::Null => "list".to_string(),
            other => text(other),
        };
        let basis_name = if basis_name.is_empty() {
            "list".to_string()
        } else {
            basis_name
        };
        let Some(pricing) = basis(&basis_name) else {
            return Err(RateCardError(format!(
                "{place}: unknown basis {basis_name:?} (one of api, dedicated, estimate, list, self_hosted)"
            )));
        };
        let mut rates = Vec::new();
        if priced(pricing) {
            let missing: Vec<&str> = required
                .iter()
                .copied()
                .filter(|rate| raw.get(*rate).is_none())
                .collect();
            if !missing.is_empty() {
                return Err(RateCardError(format!(
                    "{place}: entry {:?} is missing {missing:?}",
                    text(&raw[key])
                )));
            }
            for rate in required {
                let value = number(&raw[*rate])
                    .ok_or_else(|| RateCardError(format!("{place}: {rate} is not a number")))?;
                rates.push((rate.to_string(), value));
            }
        }
        Ok(Entry {
            matcher,
            pattern: text(&raw[key]),
            pricing,
            rates,
        })
    }

    /// Parse YAML text with the same deserialization policy as the front configuration.
    pub fn parse(yaml: &str, path: &str) -> Result<Self, RateCardError> {
        let options = serde_saphyr::options! {
            duplicate_keys: serde_saphyr::DuplicateKeyPolicy::LastWins,
            merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
            strict_booleans: true,
            reject_unsupported_tags: true,
        };
        let value: Value = serde_saphyr::from_str_with_options(yaml, options)
            .map_err(|e| RateCardError(format!("{path}: invalid YAML ({e})")))?;
        // An empty file reads as an empty mapping (Python: `yaml.safe_load(...) or {}`).
        let value = if value.is_null() {
            serde_json::json!({})
        } else {
            value
        };
        Self::from_value(&value, path)
    }

    /// Read and validate a card file; an empty path is the packaged card.
    pub fn load(path: &str) -> Result<Self, RateCardError> {
        if path.is_empty() {
            return Self::parse(PACKAGED, "packaged rate_cards.yaml");
        }
        let text = std::fs::read_to_string(Path::new(path))
            .map_err(|e| RateCardError(format!("{path}: unreadable ({e})")))?;
        Self::parse(&text, path)
    }

    fn find(&self, section: &str, provider: &str, name: &str) -> Option<&Entry> {
        self.sections
            .iter()
            .find(|(s, _)| s == section)
            .and_then(|(_, providers)| providers.iter().find(|(p, _)| p == provider))
            .and_then(|(_, entries)| entries.iter().find(|entry| entry.matches(name)))
    }
    fn unpriced_price(&self) -> Price {
        Price {
            cost_usd: 0.0,
            pricing: UNPRICED,
            version: self.version.clone(),
            entry: String::new(),
        }
    }
    fn price(&self, cost_usd: f64, pricing: &'static str, entry: String) -> Price {
        Price {
            cost_usd,
            pricing,
            version: self.version.clone(),
            entry,
        }
    }

    /// A model call. `input_tokens` is the whole prompt, cached tokens included; an `api` entry
    /// takes `reported_cost` as it stands (unpriced without one).
    pub fn tokens(
        &self,
        provider: &str,
        model: &str,
        input_tokens: u64,
        cached_tokens: u64,
        output_tokens: u64,
        reported_cost: Option<f64>,
    ) -> Price {
        let Some(entry) = self.find("llm", provider, model) else {
            return self.unpriced_price();
        };
        if entry.pricing == API {
            return match reported_cost {
                Some(cost) => self.price(cost, API, entry.key()),
                None => self.unpriced_price(),
            };
        }
        if !priced(entry.pricing) {
            return self.price(0.0, entry.pricing, entry.key());
        }
        let cached = cached_tokens.min(input_tokens);
        let fresh = input_tokens - cached;
        let cost = (fresh as f64 * entry.rate("input_per_1m")
            + cached as f64 * entry.rate("cached_input_per_1m")
            + output_tokens as f64 * entry.rate("output_per_1m"))
            / 1_000_000.0;
        self.price(cost, entry.pricing, entry.key())
    }

    /// Speech-to-text: the seconds of audio streamed to the provider.
    pub fn audio_seconds(&self, provider: &str, model: &str, seconds: f64) -> Price {
        let Some(entry) = self.find("speech_to_text", provider, model) else {
            return self.unpriced_price();
        };
        if !priced(entry.pricing) {
            return self.price(0.0, entry.pricing, entry.key());
        }
        self.price(
            seconds.max(0.0) / 60.0 * entry.rate("per_minute"),
            entry.pricing,
            entry.key(),
        )
    }

    /// Text-to-speech: the characters sent for synthesis (every request, a retry included).
    pub fn characters(&self, provider: &str, voice: &str, characters: u64) -> Price {
        let Some(entry) = self.find("text_to_speech", provider, voice) else {
            return self.unpriced_price();
        };
        if !priced(entry.pricing) {
            return self.price(0.0, entry.pricing, entry.key());
        }
        self.price(
            characters as f64 / 1000.0 * entry.rate("per_1k_characters"),
            entry.pricing,
            entry.key(),
        )
    }

    /// The minutes a telephony leg is billed: rounded up to the provider's increment; 0 s bills nothing.
    pub fn billed_minutes(&self, provider: &str, seconds: f64) -> f64 {
        let Some((_, body)) = self.telephony.iter().find(|(p, _)| p == provider) else {
            return 0.0;
        };
        if seconds <= 0.0 {
            return 0.0;
        }
        let increment = body.increment as f64;
        (seconds / increment).ceil() * increment / 60.0
    }

    /// A telephony leg: `item` (outbound_minute, media_stream_minute, ...) for `seconds` connected.
    pub fn telephony(&self, provider: &str, item: &str, seconds: f64) -> Price {
        let Some((_, body)) = self.telephony.iter().find(|(p, _)| p == provider) else {
            return self.unpriced_price();
        };
        let Some((_, rate)) = body.items.iter().find(|(name, _)| name == item) else {
            return self.unpriced_price();
        };
        let minutes = self.billed_minutes(provider, seconds);
        self.price(minutes * rate, RATE_CARD, format!("{provider}.{item}"))
    }
}
