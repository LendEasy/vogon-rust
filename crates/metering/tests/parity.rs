//! The Rust metering crate answers exactly as the Python reference does
//! (`tools/export_metering_cases.py` recorded the Python answers in `python_cases.json`), and
//! ships byte-identical copies of the shared rate card and schema.
use serde_json::Value;
use std::path::PathBuf;
use vogon_metering::{
    Price, RateCard,
    events::{self, Quantity, Tokens, Usage},
};

fn cases() -> Value {
    serde_json::from_str(include_str!("python_cases.json")).expect("python_cases.json parses")
}
fn card() -> RateCard {
    RateCard::load("").expect("the packaged card loads")
}
fn same_price(price: &Price, expected: &Value, what: &str) {
    let cost = expected["cost_usd"].as_f64().unwrap();
    assert!(
        (price.cost_usd - cost).abs() <= 1e-15 * cost.abs().max(1.0),
        "{what}: cost {} != Python {cost}",
        price.cost_usd
    );
    assert_eq!(price.pricing, expected["pricing"], "{what}: pricing");
    assert_eq!(price.version, expected["version"], "{what}: version");
    assert_eq!(price.entry, expected["entry"], "{what}: matched entry");
}
fn u(value: &Value) -> u64 {
    value.as_u64().unwrap()
}
fn f(value: &Value) -> f64 {
    value.as_f64().unwrap()
}
fn s(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[test]
fn the_packaged_card_is_the_version_python_prices_with() {
    assert_eq!(card().version, cases()["version"]);
}

#[test]
fn model_calls_are_priced_as_python_prices_them() {
    let card = card();
    for case in cases()["tokens"].as_array().unwrap() {
        let a = case["args"].as_array().unwrap();
        let price = card.tokens(
            s(&a[0]),
            s(&a[1]),
            u(&a[2]),
            u(&a[3]),
            u(&a[4]),
            a[5].as_f64(),
        );
        same_price(&price, &case["price"], &format!("tokens {a:?}"));
    }
}

#[test]
fn speech_and_phone_are_priced_as_python_prices_them() {
    let card = card();
    let all = cases();
    for case in all["audio"].as_array().unwrap() {
        let a = case["args"].as_array().unwrap();
        same_price(
            &card.audio_seconds(s(&a[0]), s(&a[1]), f(&a[2])),
            &case["price"],
            &format!("audio {a:?}"),
        );
    }
    for case in all["characters"].as_array().unwrap() {
        let a = case["args"].as_array().unwrap();
        same_price(
            &card.characters(s(&a[0]), s(&a[1]), u(&a[2])),
            &case["price"],
            &format!("characters {a:?}"),
        );
    }
    for case in all["phone"].as_array().unwrap() {
        let a = case["args"].as_array().unwrap();
        same_price(
            &card.telephony(s(&a[0]), s(&a[1]), f(&a[2])),
            &case["price"],
            &format!("phone {a:?}"),
        );
    }
    for case in all["billed_minutes"].as_array().unwrap() {
        let a = case["args"].as_array().unwrap();
        assert_eq!(
            card.billed_minutes(s(&a[0]), f(&a[1])),
            f(&case["minutes"]),
            "billed minutes {a:?}"
        );
    }
}

#[test]
fn timestamps_and_rounding_are_written_as_python_writes_them() {
    let all = cases();
    for case in all["rfc3339"].as_array().unwrap() {
        assert_eq!(
            events::rfc3339(f(&case["epoch"])),
            s(&case["text"]),
            "rfc3339 {}",
            case["epoch"]
        );
    }
    for case in all["round"].as_array().unwrap() {
        let digits = case["digits"].as_u64().unwrap() as usize;
        assert_eq!(
            events::round_to(f(&case["value"]), digits),
            f(&case["rounded"]),
            "round {case}"
        );
    }
}

fn price_for(card: &RateCard, spec: &[Value]) -> Price {
    match s(&spec[0]) {
        "audio" => card.audio_seconds(s(&spec[1]), s(&spec[2]), f(&spec[3])),
        "characters" => card.characters(s(&spec[1]), s(&spec[2]), u(&spec[3])),
        "phone" => card.telephony(s(&spec[1]), s(&spec[2]), f(&spec[3])),
        _ => card.tokens(
            s(&spec[1]),
            s(&spec[2]),
            u(&spec[3]),
            u(&spec[4]),
            u(&spec[5]),
            spec[6].as_f64(),
        ),
    }
}
fn quantity(value: &Value) -> Quantity {
    if value.is_u64() {
        Quantity::Count(u(value))
    } else {
        Quantity::Seconds(f(value))
    }
}
fn build(inputs: &Value, event_id: &str) -> Result<Value, events::MeteringEventError> {
    let card = card();
    let tokens = inputs
        .get("tokens")
        .filter(|t| !t.is_null())
        .map(|t| Tokens {
            input: u(&t["input"]),
            cached_input: u(&t["cached_input"]),
            output: u(&t["output"]),
        });
    let usage = Usage {
        source: s(&inputs["source"]),
        service: s(&inputs["service"]),
        session_id: s(&inputs["session_id"]),
        customer_id: s(&inputs["customer_id"]),
        workflow_id: s(&inputs["workflow_id"]),
        phase: s(&inputs["phase"]),
        provider: s(&inputs["provider"]),
        item: s(&inputs["item"]),
        task: inputs.get("task").and_then(Value::as_str).unwrap_or(""),
        start: f(&inputs["start"]),
        end: f(&inputs["end"]),
        quantity: quantity(&inputs["quantity"]),
        billed_quantity: inputs.get("billed_quantity").map(quantity),
        tokens,
        event_id: Some(event_id),
    };
    events::usage_event(
        &usage,
        &price_for(&card, inputs["price"].as_array().unwrap()),
    )
}

#[test]
fn events_are_the_same_json_python_writes() {
    for case in cases()["events"].as_array().unwrap() {
        let event = build(&case["inputs"], s(&case["event_id"])).expect("a valid event");
        assert_eq!(event, case["event"], "event {}", case["event_id"]);
    }
}

#[test]
fn the_events_python_refuses_are_refused() {
    for case in cases()["invalid"].as_array().unwrap() {
        assert!(
            build(&case["inputs"], "invalid").is_err(),
            "accepted: {}",
            case["label"]
        );
    }
}

/// The Python gateway's tree, when it is beside this one (or mounted at /voice-gateway).
fn python_metering() -> Option<PathBuf> {
    let beside = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../voice-gateway/vogon/gateway/metering");
    [
        beside,
        PathBuf::from("/voice-gateway/vogon/gateway/metering"),
    ]
    .into_iter()
    .find(|p| p.join("rate_cards.yaml").exists())
}

#[test]
fn the_shared_files_are_the_python_services_copies() {
    let Some(reference) = python_metering() else {
        eprintln!("skipped: the voice-gateway tree is not beside this one");
        return;
    };
    for name in ["rate_cards.yaml", "metering_event.v1.schema.json"] {
        let ours = std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(name)).unwrap();
        let theirs = std::fs::read(reference.join(name)).unwrap();
        assert!(
            ours == theirs,
            "{name} differs from the Python copy: copy it and re-run tools/export_metering_cases.py"
        );
    }
}

#[test]
fn the_parity_cases_were_recorded_from_the_current_python_files() {
    let Some(reference) = python_metering() else {
        eprintln!("skipped: the voice-gateway tree is not beside this one");
        return;
    };
    let recorded = cases()["sources"].clone();
    for (path, digest) in recorded.as_object().unwrap() {
        let name = path.rsplit('/').next().unwrap();
        let bytes = std::fs::read(reference.join(name)).unwrap();
        assert_eq!(
            &Value::String(sha256_hex(&bytes)),
            digest,
            "{path} changed since the cases were recorded: re-run tools/export_metering_cases.py"
        );
    }
}

/// SHA-256 (FIPS 180-4), enough for a provenance check without another dependency.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    let bits = (data.len() as u64) * 8;
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [
                t1.wrapping_add(t2),
                v[0],
                v[1],
                v[2],
                v[3].wrapping_add(t1),
                v[4],
                v[5],
                v[6],
            ];
        }
        for (slot, value) in h.iter_mut().zip(v) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}
