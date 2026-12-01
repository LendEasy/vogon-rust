//! A phone session meters what the call used of the services it drives, written to the metering
//! log at close: the STT seconds the provider acknowledged, the characters of every accepted TTS
//! request (a retry included, counted as Python counts them), the media stream from its start
//! event to close, and the per-call model-call totals.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    net::TcpListener,
    sync::Mutex,
    time::{Duration, timeout},
};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use vogon_clocks::Clock;
use vogon_metering::{Meter, ModelTotals, log};
use vogon_speech_providers::{
    Result,
    config::{ApiKey, SpeechSettings},
    stt::SttConfig,
    tts::TtsConfig,
};
use vogon_transport::{
    session::{Config, Response, Session},
    wire::{Frame, Sink},
};

struct Capture(Arc<Mutex<Vec<Frame>>>);
impl Sink for Capture {
    fn send(&mut self, frame: Frame) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            self.0.lock().await.push(frame);
            Ok(())
        })
    }
}
fn settings() -> SpeechSettings {
    SpeechSettings {
        key: ApiKey::new("local-test-key".into()).unwrap(),
        browser: SttConfig::default(),
        phone: SttConfig {
            encoding: "mulaw".into(),
            sample_rate: 8000,
            ..Default::default()
        },
        tts: TtsConfig::default(),
        phone_tts: TtsConfig {
            encoding: "mulaw".into(),
            sample_rate: 8000,
            ..Default::default()
        },
    }
}
async fn listen() -> (TcpListener, String) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", l.local_addr().unwrap());
    (l, url)
}
/// An STT socket that counts the audio bytes it received.
async fn stt_server(listener: TcpListener, received: Arc<AtomicUsize>) {
    let mut socket = accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    while let Some(Ok(message)) = socket.next().await {
        match message {
            Message::Text(text) if text.contains("CloseStream") => {
                let _ = socket.close(None).await;
                break;
            }
            Message::Binary(bytes) => {
                received.fetch_add(bytes.len(), Ordering::SeqCst);
            }
            _ => {}
        }
    }
}
async fn answer(
    socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    text: &str,
) {
    let value: Value = serde_json::from_str(text).unwrap();
    match value["type"].as_str() {
        Some("Flush") => {
            socket
                .send(Message::Binary(vec![255; 160].into()))
                .await
                .unwrap();
            socket
                .send(Message::Text(json!({"type":"Flushed"}).to_string().into()))
                .await
                .unwrap();
        }
        Some("Clear") => {
            socket
                .send(Message::Text(json!({"type":"Cleared"}).to_string().into()))
                .await
                .unwrap();
        }
        _ => {}
    }
}
async fn tts_server(listener: TcpListener) {
    let mut socket = accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        answer(&mut socket, &text).await;
    }
}
fn meter(name: &str) -> Arc<Meter> {
    let dir = std::env::temp_dir().join(format!(
        "vogon-transport-metering-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    Arc::new(Meter::open(dir.join("metering.jsonl")))
}
fn by_service(meter: &Meter) -> std::collections::BTreeMap<String, Value> {
    meter.log.flush();
    log::read(meter.log.path())
        .into_iter()
        .map(|event| {
            (
                event["data"]["service"].as_str().unwrap().to_string(),
                event["data"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_phone_call_writes_its_speech_stream_and_model_usage_at_close() {
    let (sl, su) = listen().await;
    let (tl, tu) = listen().await;
    let received = Arc::new(AtomicUsize::new(0));
    let st = tokio::spawn(stt_server(sl, received.clone()));
    let tt = tokio::spawn(tts_server(tl));
    let meter = meter("phone");
    let judge = ModelTotals::new("cerebras", "gpt-oss-120b", "barge_judge");
    judge.add("", 1400, 0, 240);
    let config = Config {
        meter: Some(meter.call("call-7", "acme", "acme/collections")),
        model_totals: vec![judge],
        ..Config::default()
    };
    let (mut call, _events) = Session::connect(
        config,
        &settings(),
        Box::new(Capture(Arc::new(Mutex::new(vec![])))),
        Clock::default(),
        &su,
        &tu,
    )
    .await
    .unwrap();
    call.text(json!({"event":"start","streamSid":"MZmeter"}))
        .await
        .unwrap();
    // "José" is 4 characters and 5 bytes: Deepgram bills characters, as Python's len counts them.
    let text = "Welcome, José.";
    let report = timeout(
        Duration::from_secs(3),
        call.send_response(Response {
            text: text.into(),
            audio_id: "a".into(),
            ..Default::default()
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_eq!(report.status, "complete");
    for _ in 0..50 {
        call.binary(vec![255; 160]).await.unwrap();
    }
    call.close().await.unwrap();
    st.await.unwrap();
    tt.await.unwrap();

    let events = by_service(&meter);
    assert_eq!(
        events.keys().cloned().collect::<Vec<_>>(),
        ["llm", "stt", "telephony", "tts"]
    );
    for data in events.values() {
        assert_eq!(
            (
                data["session_id"].as_str(),
                data["customer_id"].as_str(),
                data["workflow_id"].as_str()
            ),
            (Some("call-7"), Some("acme"), Some("acme/collections"))
        );
    }
    let stt = &events["stt"];
    let acknowledged = received.load(Ordering::SeqCst) as f64 / 8000.0;
    assert!(acknowledged > 0.0, "the session streamed audio to STT");
    assert_eq!(
        stt["quantity"].as_f64().unwrap(),
        vogon_metering::events::round_to(acknowledged, 3)
    );
    assert_eq!(
        (stt["item"].as_str(), stt["unit"].as_str()),
        (Some("flux-general-en"), Some("s"))
    );
    let tts = &events["tts"];
    assert_eq!(tts["quantity"], text.chars().count() as u64);
    assert_eq!(tts["quantity"], 14);
    let stream = &events["telephony"];
    assert_eq!(stream["item"], "media_stream_minute");
    assert!(stream["start_time"].as_str() <= stream["end_time"].as_str());
    assert!(stream["quantity"].as_f64().unwrap() > 0.0);
    assert_eq!(stream["unit"], "s");
    let judge = &events["llm"];
    assert_eq!(
        (judge["task"].as_str(), judge["quantity"].as_u64()),
        (Some("barge_judge"), Some(1640))
    );
}

#[tokio::test]
async fn a_retried_line_is_billed_for_both_requests() {
    let (sl, su) = listen().await;
    let (tl, tu) = listen().await;
    let st = tokio::spawn(stt_server(sl, Arc::new(AtomicUsize::new(0))));
    let retry_text = Arc::new(Mutex::new(String::new()));
    let captured = retry_text.clone();
    // The first socket sends part of the line and dies; the second answers the re-speak.
    let tt = tokio::spawn(async move {
        let mut first = accept_async(tl.accept().await.unwrap().0).await.unwrap();
        for _ in 0..4 {
            first.next().await.unwrap().unwrap();
        }
        first
            .send(Message::Binary(vec![255; 160].into()))
            .await
            .unwrap();
        first
            .send(Message::Text(json!({"type":"Flushed"}).to_string().into()))
            .await
            .unwrap();
        first
            .send(Message::Binary(vec![255; 160].into()))
            .await
            .unwrap();
        first.close(None).await.unwrap();
        drop(first);
        let mut next = accept_async(tl.accept().await.unwrap().0).await.unwrap();
        while let Some(Ok(Message::Text(text))) = next.next().await {
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["type"] == "Speak" {
                captured
                    .lock()
                    .await
                    .push_str(value["text"].as_str().unwrap());
            }
            answer(&mut next, &text).await;
        }
    });
    let meter = meter("retry");
    let config = Config {
        meter: Some(meter.call("call-8", "acme", "acme")),
        ..Config::default()
    };
    let (mut call, _) = Session::connect(
        config,
        &settings(),
        Box::new(Capture(Arc::new(Mutex::new(vec![])))),
        Clock::default(),
        &su,
        &tu,
    )
    .await
    .unwrap();
    call.text(json!({"event":"start","streamSid":"MZ"}))
        .await
        .unwrap();
    let line = "This is the fully completed first sentence. This is the second sentence that needs another attempt.";
    timeout(
        Duration::from_secs(3),
        call.send_response(Response {
            text: line.into(),
            audio_id: "retry".into(),
            ..Default::default()
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    call.close().await.unwrap();
    st.await.unwrap();
    tt.await.unwrap();
    let retried = retry_text.lock().await.clone();
    assert!(retried.starts_with("Sorry about that."));
    let first_request =
        vogon_playback::stream::SentenceStream::new(line.into(), "retry".into(), 500.0).sentences;
    let expected: usize = first_request
        .iter()
        .map(|s| s.chars().count())
        .sum::<usize>()
        + retried.chars().count();
    assert_eq!(by_service(&meter)["tts"]["quantity"], expected as u64);
}
