//! One call's meter writes priced events, in the class's unit, to the one metering file; many
//! writers on one file never interleave a line.
use serde_json::Value;
use std::sync::Arc;
use vogon_metering::{CallMeter, Meter, MeteringLog, ModelUsage, events, log};

const T0: f64 = 1_764_590_000.0;

fn meter(dir: &std::path::Path) -> (CallMeter, Arc<Meter>) {
    let meter = Arc::new(Meter::open("", dir.join("metering").join("metering.jsonl")).unwrap());
    (meter.call("call-1", "acme", "acme/collections"), meter)
}
fn written(meter: &Meter) -> Vec<Value> {
    meter.log.flush();
    log::read(meter.log.path())
}
fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("vogon-metering-{name}-{}", uuid_like()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn uuid_like() -> String {
    format!("{}-{:?}", std::process::id(), std::time::SystemTime::now())
        .replace(|c: char| !c.is_ascii_alphanumeric(), "")
}

#[test]
fn a_calls_usage_becomes_priced_events_of_that_call_and_customer() {
    let dir = temp("call");
    let (call, meter) = meter(&dir);
    let stt = call
        .stt("deepgram", "flux-general-en", 215.0, T0, T0 + 216.0)
        .unwrap();
    let tts = call
        .tts("deepgram", "aura-2-thalia-en", 2354, T0, T0 + 216.0)
        .unwrap();
    let stream = call
        .telephony("twilio", "media_stream_minute", 215.0, T0 + 1.0, T0 + 216.0)
        .unwrap();
    let rounded = |x: f64| (x * 10_000.0).round() / 10_000.0;
    assert_eq!(
        [
            rounded(stt.cost_usd),
            rounded(tts.cost_usd),
            rounded(stream.cost_usd)
        ],
        [0.0233, 0.0706, 0.0176]
    );
    let events = written(&meter);
    assert_eq!(events.len(), 3);
    for event in &events {
        events::validate(event).unwrap();
        assert_eq!(event["source"], "voice-gateway");
        assert_eq!(event["subject"], "acme");
        assert_eq!(event["data"]["session_id"], "call-1");
        assert_eq!(event["data"]["workflow_id"], "acme/collections");
        assert_eq!(event["data"]["rate_card"], "2026-12-01");
    }
    let phone = &events[2]["data"];
    assert_eq!(
        (
            phone["quantity"].as_f64(),
            phone["billed_quantity"].as_f64(),
            phone["unit"].as_str()
        ),
        (Some(215.0), Some(240.0), Some("s"))
    );
    assert_eq!(phone["duration_ms"], 215_000);
    assert_eq!(events[1]["data"]["unit"], "{character}");
}

#[test]
fn model_calls_carry_their_token_split_and_an_api_figure_is_kept() {
    let dir = temp("model");
    let (call, meter) = meter(&dir);
    let judge = ModelUsage {
        provider: "cerebras".into(),
        model: "gpt-oss-120b".into(),
        tag: "barge_judge".into(),
        calls: 2,
        input_tokens: 1400,
        cached_tokens: 0,
        output_tokens: 240,
        reported_cost: None,
    };
    let price = call.model(&judge, T0, T0 + 60.0).unwrap();
    assert!((price.cost_usd - (1400.0 * 0.35 + 240.0 * 0.75) / 1e6).abs() < 1e-15);
    let jev = ModelUsage {
        provider: "openrouter".into(),
        model: "typesafe/jev".into(),
        tag: "front_move".into(),
        calls: 1,
        input_tokens: 900,
        cached_tokens: 0,
        output_tokens: 12,
        reported_cost: Some(0.00031),
    };
    assert_eq!(call.model(&jev, T0, T0 + 0.42).unwrap().pricing, "api");
    let events = written(&meter);
    assert_eq!(events[0]["type"], "metering.llm");
    assert_eq!(
        events[0]["data"]["tokens"],
        serde_json::json!({"input": 1400, "cached_input": 0, "output": 240})
    );
    assert_eq!(events[0]["data"]["quantity"], 1640);
    assert_eq!(events[1]["data"]["duration_ms"], 420);
}

#[test]
fn an_unknown_voice_is_written_unpriced_never_defaulted() {
    let dir = temp("unpriced");
    let (call, meter) = meter(&dir);
    let price = call.tts("deepgram", "orpheus-1", 100, T0, T0).unwrap();
    assert!(price.unpriced() && price.cost_usd == 0.0);
    assert_eq!(written(&meter)[0]["data"]["pricing"], "unpriced");
}

#[test]
fn a_malformed_event_is_refused_and_nothing_is_written() {
    let dir = temp("malformed");
    let (call, meter) = meter(&dir);
    assert!(
        call.stt("deepgram", "flux-general-en", 1.0, T0, T0 - 1.0)
            .is_err()
    );
    assert!(written(&meter).is_empty());
}

#[test]
fn writers_appending_to_one_file_never_interleave_a_line() {
    let dir = temp("concurrent");
    let path = dir.join("metering.jsonl");
    let card = vogon_metering::RateCard::load("").unwrap();
    let threads: Vec<_> = (0..4)
        .map(|writer| {
            let path = path.clone();
            let card = card.clone();
            std::thread::spawn(move || {
                // each writer its own log (its own descriptor), as separate processes would be
                let log = MeteringLog::open(&path);
                let price = card.characters("deepgram", "aura-2-thalia-en", 1000);
                for n in 0..300 {
                    let usage = events::Usage {
                        source: "writer",
                        service: "tts",
                        session_id: &format!("call-{writer}-{n}"),
                        customer_id: &"acme".repeat(40),
                        workflow_id: &"w".repeat(200),
                        phase: "live",
                        provider: "deepgram",
                        item: "aura-2-thalia-en",
                        task: "",
                        start: T0,
                        end: T0 + 1.0,
                        quantity: events::Quantity::Count(1000),
                        billed_quantity: None,
                        tokens: None,
                        event_id: None,
                    };
                    log.write(&events::usage_event(&usage, &price).unwrap())
                        .unwrap();
                }
                log.close();
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1200);
    let ids: std::collections::HashSet<String> = lines
        .iter()
        .map(|line| {
            serde_json::from_str::<Value>(line).expect("every line parses")["id"]
                .as_str()
                .unwrap()
                .into()
        })
        .collect();
    assert_eq!(ids.len(), 1200);
}

#[test]
fn a_closed_log_refuses_writes() {
    let dir = temp("closed");
    let (call, meter) = meter(&dir);
    meter.log.close();
    assert!(
        call.tts("deepgram", "aura-2-thalia-en", 10, T0, T0)
            .is_err()
    );
}

#[test]
fn the_default_path_is_the_python_services_default() {
    assert_eq!(
        vogon_metering::log_path("", "./storage"),
        std::path::PathBuf::from("./storage/metering/metering.jsonl")
    );
    assert_eq!(
        vogon_metering::log_path("/var/m.jsonl", "./storage"),
        std::path::PathBuf::from("/var/m.jsonl")
    );
}
