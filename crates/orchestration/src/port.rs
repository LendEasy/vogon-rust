//! Transport and future recording/escalation boundaries. No application reasoning lives here.
use crate::{Error, Future, Result, boxed};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc};
use vogon_clocks::Clock;
use vogon_contracts::{CallConfig, EscalationOrder, SpeakCommand};
use vogon_front::{
    bootstrap::{Clients, Identity},
    config::Artifact,
    source::Source,
};
use vogon_playback::delivery::DeliveryReport;
use vogon_speech_providers::{
    client::{STT_ENDPOINT, TTS_ENDPOINT},
    config::SpeechSettings,
};
use vogon_transport::{
    engine::Mode,
    session::{Config, Response, Session},
    wire::Sink,
};
/// Authenticated input from the future HTTP/WebSocket host; bounded before entering the call.
#[derive(Clone, Debug)]
pub enum Input {
    Json(Value),
    Binary(Vec<u8>),
    Disconnect,
}
/// Narrow independently callable adapter; implementations must not hold a global lock across I/O.
pub trait Port: Send + Sync + 'static {
    /// Feed media/control while requests or speech are outstanding; true means hangup.
    fn input(&self, input: Input) -> Future<'_, bool>;
    /// Emit one speech command using transport generation checks and delivery accounting.
    fn speak(
        &self,
        command: SpeakCommand,
        generation: Option<u64>,
    ) -> Future<'_, Option<DeliveryReport>>;
    /// Send a gateway/client control event.
    fn client_event(&self, value: Value) -> Future<'_, ()>;
    /// Read playback generation without waiting for network operations.
    fn generation(&self) -> Future<'_, Option<u64>>;
    /// Pause/resume reasoning silence or apply a returned ladder/grace policy.
    fn silence(&self, change: Silence) -> Future<'_, ()>;
    /// Interrupt active output before shutting down a call.
    fn interrupt(&self) -> Future<'_, ()>;
    /// Drain providers and release native worker after orchestration tasks stop.
    fn close(&self) -> Future<'_, ()>;
    /// Wait for handoff playback receipts before a transfer redirect.
    fn heard(&self, cap: Duration) -> Future<'_, bool>;
}
/// Explicit clock operations, keeping clocks out of application state.
#[derive(Clone, Debug)]
pub enum Silence {
    Pause,
    Resume,
    Grace(f64),
    Ladder(String),
}
/// Result of constructing a transport from the application-provided configuration.
pub struct Opened {
    pub port: Arc<dyn Port>,
    pub events: mpsc::UnboundedReceiver<Value>,
    pub source: Option<Arc<Source>>,
}
/// Startup seam: provider sockets are opened only after StartCall succeeds.
pub trait Factory: Send + Sync + 'static {
    /// Build one call and optionally install a per-call front source.
    fn open(&self, config: CallConfig, clock: Clock) -> Future<'_, Opened>;
    /// The turn service refused to start the call: tell the caller why, if the wire can say it.
    /// Called instead of `open`; nothing was built.
    fn refuse(&self, _refusal: &crate::Refusal) -> Future<'_, ()> {
        boxed(async { Ok(()) })
    }
}
/// Module 11/12 integration seams. Escalation yields a fact; artifact completion is awaited.
pub trait Hooks: Send + Sync + 'static {
    /// Apply recording policy before audio starts.
    fn configure(&self, config: CallConfig) -> Future<'_, ()>;
    /// Prepare transfer audio while handoff speech plays; no redirect/dial may happen here.
    fn prepare_escalation(&self, _: EscalationOrder) -> Future<'_, ()> {
        boxed(async { Ok(()) })
    }
    /// Perform an application-composed escalation order after its handoff speech.
    fn escalate(&self, order: EscalationOrder) -> Future<'_, Value>;
    /// Flush recording/observability artifacts after transport close.
    fn finish(&self, call_id: String, reason: String) -> Future<'_, ()>;
}
/// Explicit unimplemented external hooks; never reports a successful transfer/upload.
pub struct NoHooks;
impl Hooks for NoHooks {
    fn configure(&self, _: CallConfig) -> Future<'_, ()> {
        boxed(async { Ok(()) })
    }
    fn escalate(&self, order: EscalationOrder) -> Future<'_, Value> {
        boxed(async move {
            Ok(
                json!({"kind":"escalation_outcome","status":"failed","target":order.targets.first().map(|t|t.label.as_str()).unwrap_or(""),"detail":"escalation_module_not_installed","escalation_id":order.escalation_id}),
            )
        })
    }
    fn finish(&self, _: String, _: String) -> Future<'_, ()> {
        boxed(async { Ok(()) })
    }
}
/// Production adapter with only a short pointer lock. Methods clone Session before awaiting I/O.
pub struct SessionPort {
    session: Mutex<Option<Arc<Session>>>,
}
impl SessionPort {
    /// Transfer exclusive lifecycle ownership to the orchestrator.
    pub fn new(session: Session) -> Self {
        Self {
            session: Mutex::new(Some(Arc::new(session))),
        }
    }
    async fn get(&self) -> Result<Arc<Session>> {
        self.session
            .lock()
            .await
            .clone()
            .ok_or_else(|| Error::new("transport_closed"))
    }
}
fn transport_error(e: vogon_speech_providers::Error) -> Error {
    Error(e.code, None)
}
impl Port for SessionPort {
    fn input(&self, input: Input) -> Future<'_, bool> {
        boxed(async move {
            let s = self.get().await?;
            match input {
                Input::Json(v) => s.text(v).await.map_err(transport_error),
                Input::Binary(v) => {
                    s.binary(v).await.map_err(transport_error)?;
                    Ok(false)
                }
                Input::Disconnect => Ok(true),
            }
        })
    }
    fn speak(
        &self,
        c: SpeakCommand,
        generation: Option<u64>,
    ) -> Future<'_, Option<DeliveryReport>> {
        boxed(async move {
            let s = self.get().await?;
            let r = Response {
                text: c.text,
                audio_id: c.audio_id,
                protected: c.protected,
                absorb: c.absorb_barge,
                generation,
                ..Default::default()
            };
            let result = if c.play_after == "line_quiet" {
                s.send_held_response(r).await
            } else {
                s.send_response(r).await
            };
            match result {
                Err(e) if e.code == "playback_rejected" => Ok(None),
                other => other.map_err(transport_error),
            }
        })
    }
    fn client_event(&self, value: Value) -> Future<'_, ()> {
        boxed(async move {
            self.get()
                .await?
                .client_event(value)
                .await
                .map_err(transport_error)
        })
    }
    fn generation(&self) -> Future<'_, Option<u64>> {
        boxed(async move { Ok(self.get().await?.playback_generation().await) })
    }
    fn silence(&self, c: Silence) -> Future<'_, ()> {
        boxed(async move {
            let s = self.get().await?;
            match c {
                Silence::Pause => s.pause_silence().await,
                Silence::Resume => s.resume_silence().await,
                Silence::Grace(n) => s.grant_silence_grace(n).await,
                Silence::Ladder(n) => s.select_silence_ladder(&n).await,
            };
            Ok(())
        })
    }
    fn interrupt(&self) -> Future<'_, ()> {
        boxed(async move { self.get().await?.interrupt().await.map_err(transport_error) })
    }
    fn heard(&self, cap: Duration) -> Future<'_, bool> {
        boxed(async move { Ok(self.get().await?.wait_playout_heard(cap).await) })
    }
    fn close(&self) -> Future<'_, ()> {
        boxed(async move {
            let session = self.session.lock().await.take();
            if let Some(s) = session {
                let mut s = Arc::try_unwrap(s).map_err(|_| Error::new("transport_still_in_use"))?;
                let result = s.close().await.map_err(transport_error);
                *self.session.lock().await = Some(Arc::new(s));
                result?;
            }
            Ok(())
        })
    }
}
/// Concrete factory retaining module-1 resolution and native streaming provider settings.
/// Each factory owns one caller Sink; create one per call. It never loads dotenv itself.
pub struct SessionFactory {
    pub settings: Value,
    pub profile: Value,
    pub mode: Mode,
    pub speech: Option<SpeechSettings>,
    pub clients: Clients,
    pub lender: String,
    pub seed: u64,
    pub sink: Mutex<Option<Box<dyn Sink>>>,
    pub initial_frame: Option<Value>,
    pub stt_endpoint: String,
    pub tts_endpoint: String,
    /// The call's meter (None meters nothing): the session writes the call's speech and media
    /// usage at close, and the gateway's own model calls are metered through per-call clients.
    pub meter: Option<vogon_metering::CallMeter>,
}
impl SessionFactory {
    /// Standard endpoints; tests may override these with local WebSocket fixtures.
    pub fn endpoints() -> (String, String) {
        (STT_ENDPOINT.into(), TTS_ENDPOINT.into())
    }
    /// The call's own copies of the shared model clients, each reporting into the call's meter:
    /// the barge judge's and the front model's Cerebras completions into totals written at close,
    /// every Jev decision (the front model's move, the line detector) as its own event.
    fn metered_clients(&self, config: &mut Config) -> Clients {
        let mut clients = self.clients.clone();
        let Some(meter) = self.meter.clone() else {
            return clients;
        };
        for (client, tag) in [
            (&mut clients.judge, "barge_judge"),
            (&mut clients.front, "front_generate"),
        ] {
            if let Some(client) = client {
                let totals = vogon_metering::ModelTotals::new("cerebras", &client.model, tag);
                let sink = totals.clone();
                client.usage = Some(Arc::new(
                    move |model: &str, input: u64, cached: u64, output: u64| {
                        sink.add(model, input, cached, output)
                    },
                ));
                config.model_totals.push(totals);
            }
        }
        if let Some(jev) = &mut clients.jev {
            jev.tracer = Some(Arc::new(move |trace: vogon_front::jev::Trace| {
                // A decision that failed for good returned no usage: no event.
                let Some(result) = trace.result else { return };
                let end = vogon_metering::wall_clock();
                let usage = vogon_metering::ModelUsage {
                    provider: "openrouter".into(),
                    model: if result.model.is_empty() {
                        trace.model.clone()
                    } else {
                        result.model.clone()
                    },
                    tag: trace.tag.clone(),
                    calls: 1,
                    input_tokens: result.input_tokens.max(0) as u64,
                    cached_tokens: 0,
                    output_tokens: result.output_tokens.max(0) as u64,
                    provider_reported_cost_usd: Some(result.cost_usd),
                };
                if let Err(error) =
                    meter.model(&usage, end - trace.latency_ms.max(0.0) / 1000.0, end)
                {
                    vogon_observability::emit(
                        vogon_observability::Level::Error,
                        "orchestration",
                        "metering_failed",
                        json!({"call_id": meter.session_id, "tag": trace.tag, "error": error.0}),
                    );
                }
            }));
        }
        config.meter = self.meter.clone();
        clients
    }
}
/// The call's front artifact (`CallConfig.front`), linted as the words the gateway may say on its own:
/// the application sends it per call and the gateway reads no file. None without one, or when it does not
/// parse (reported); a pool that fails the guards is dropped and reported, the others stay.
fn call_artifact(call: &CallConfig, settings: &Value) -> Option<Artifact> {
    let front = call.front.as_ref()?;
    let max_words = settings["front_max_words"].as_u64().unwrap_or(20) as usize;
    match Artifact::from_value(&json!(front), max_words) {
        Ok(artifact) => {
            if !artifact.rejected.is_empty() {
                vogon_observability::emit(
                    vogon_observability::Level::Warn,
                    "orchestration",
                    "front_pools_rejected",
                    json!({"pools": artifact.rejected}),
                );
            }
            Some(artifact)
        }
        Err(error) => {
            vogon_observability::emit(
                vogon_observability::Level::Warn,
                "orchestration",
                "front_artifact_invalid",
                json!({"code": error.code}),
            );
            None
        }
    }
}
impl Factory for SessionFactory {
    /// The browser and text wires carry a fatal `server.error` with the refusal's code and message
    /// (the Python gateway's handler, 2026-12-05); a phone caller has no such channel.
    fn refuse(&self, refusal: &crate::Refusal) -> Future<'_, ()> {
        let frame = json!({"type":"server.error","payload":{"code":refusal.code,"message":refusal.message,"fatal":true}});
        boxed(async move {
            if self.mode == Mode::Twilio {
                return Ok(());
            }
            let Some(mut sink) = self.sink.lock().await.take() else {
                return Ok(());
            };
            sink.send(vogon_transport::wire::Frame::Json(frame))
                .await
                .map_err(|_| Error::new("caller_send_failed"))
        })
    }
    fn open(&self, call: CallConfig, clock: Clock) -> Future<'_, Opened> {
        boxed(async move {
            let value = json!(call);
            let snapshot = vogon_configuration::resolve_call_snapshot(&self.profile, &value)
                .map_err(|_| Error::new("invalid_call_snapshot"))?;
            let mut config = Config::from_snapshot(self.mode, &self.settings, &snapshot)
                .map_err(transport_error)?;
            let clients = self.metered_clients(&mut config);
            config.judge = clients.judge.clone();
            config.line_client = clients.jev.clone();
            let sink = self
                .sink
                .lock()
                .await
                .take()
                .ok_or_else(|| Error::new("caller_sink_already_used"))?;
            let (session, events) = if self.mode == Mode::Text {
                Session::text_only(config, sink, clock.clone()).await
            } else {
                let speech = self
                    .speech
                    .as_ref()
                    .ok_or_else(|| Error::new("missing_speech_settings"))?
                    .for_call(&value);
                Session::connect(
                    config,
                    &speech,
                    sink,
                    clock.clone(),
                    &self.stt_endpoint,
                    &self.tts_endpoint,
                )
                .await
            }
            .map_err(transport_error)?;
            if let Some(frame) = &self.initial_frame {
                session.text(frame.clone()).await.map_err(transport_error)?;
            }
            let source = if self.mode == Mode::Text {
                None
            } else {
                clients
                    .source(
                        &self.settings,
                        call_artifact(&call, &self.settings),
                        Identity {
                            agent: &call.persona_name,
                            lender: &self.lender,
                            borrower: call
                                .name_hint
                                .as_deref()
                                .unwrap_or("")
                                .split_whitespace()
                                .next()
                                .unwrap_or(""),
                        },
                        clock,
                        self.seed,
                    )
                    .map_err(|e| Error(e.code, None))?
                    .map(Arc::new)
            };
            Ok(Opened {
                port: Arc::new(SessionPort::new(session)),
                events,
                source,
            })
        })
    }
}

#[cfg(test)]
mod metering_tests {
    use super::*;
    use vogon_front::{
        http::{Http, Key},
        jev, judge,
    };

    fn http() -> Http {
        Http::new(
            "https://example.invalid/v1",
            Key::new("fixture".into()).unwrap(),
        )
        .unwrap()
    }
    fn factory(meter: Option<vogon_metering::CallMeter>) -> SessionFactory {
        let judge = |model: &str| judge::Client {
            http: http(),
            model: model.into(),
            timeout_ms: 100,
            usage: None,
        };
        SessionFactory {
            settings: json!({}),
            profile: json!({}),
            mode: Mode::Twilio,
            speech: None,
            clients: Clients {
                jev: Some(jev::Client {
                    http: http(),
                    model: "typesafe/jev".into(),
                    timeout_ms: 100,
                    tracer: None,
                }),
                front: Some(judge("qwen-3.8-27b")),
                judge: Some(judge("gpt-oss-120b")),
            },
            lender: String::new(),
            seed: 1,
            sink: Mutex::new(None),
            initial_frame: None,
            stt_endpoint: String::new(),
            tts_endpoint: String::new(),
            meter,
        }
    }
    fn trace(result: Option<jev::DecisionResult>) -> jev::Trace {
        jev::Trace {
            tag: "front_move".into(),
            state: json!({}),
            questions: json!({}),
            result,
            error: None,
            model: "typesafe/jev".into(),
            latency_ms: 420.0,
            attempts: 1,
        }
    }

    /// The per-call clients report into the call's meter: the barge judge's and the front model's
    /// Cerebras usage into totals the session writes at close, each Jev decision as its own event.
    #[test]
    fn the_calls_clients_report_their_usage_to_its_meter() {
        let dir = std::env::temp_dir().join(format!(
            "vogon-orchestration-metering-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let meter = Arc::new(vogon_metering::Meter::open(dir.join("metering.jsonl")));
        let factory = factory(Some(meter.call("call-3", "acme", "acme/collections")));
        let mut config = Config::default();
        let clients = factory.metered_clients(&mut config);
        assert!(config.meter.is_some());
        assert!(
            factory.clients.judge.as_ref().unwrap().usage.is_none(),
            "the shared clients are untouched"
        );
        (clients.judge.as_ref().unwrap().usage.as_ref().unwrap())("gpt-oss-120b", 700, 0, 120);
        (clients.judge.as_ref().unwrap().usage.as_ref().unwrap())("gpt-oss-120b", 700, 0, 120);
        (clients.front.as_ref().unwrap().usage.as_ref().unwrap())("", 1500, 1200, 30);
        let totals: Vec<_> = config.model_totals.iter().map(|t| t.snapshot()).collect();
        assert_eq!(
            totals
                .iter()
                .map(|t| (t.tag.as_str(), t.calls, t.input_tokens))
                .collect::<Vec<_>>(),
            [("barge_judge", 2, 1400), ("front_generate", 1, 1500)]
        );
        assert_eq!(
            totals[1].model, "qwen-3.8-27b",
            "an answer naming no model keeps the configured one"
        );
        let tracer = clients.jev.as_ref().unwrap().tracer.clone().unwrap();
        tracer(trace(Some(jev::DecisionResult {
            answers: Default::default(),
            latency_ms: 420.0,
            input_tokens: 900,
            output_tokens: 12,
            cost_usd: 0.00031,
            model: "typesafe/jev".into(),
            request_id: "r".into(),
        })));
        tracer(trace(None)); // failed for good: no usage, no event
        meter.log.flush();
        let events = vogon_metering::log::read(meter.log.path());
        assert_eq!(events.len(), 1);
        let data = &events[0]["data"];
        assert_eq!(
            (data["provider"].as_str(), data["task"].as_str()),
            (Some("openrouter"), Some("front_move"))
        );
        assert_eq!(
            (data["session_id"].as_str(), data["duration_ms"].as_i64()),
            (Some("call-3"), Some(420))
        );
        // the cost OpenRouter reported, recorded as measured: billing prices Jev calls by it
        assert_eq!(data["provider_reported_cost_usd"].as_f64(), Some(0.00031));
    }

    #[test]
    fn a_factory_without_a_meter_hands_out_the_shared_clients() {
        let factory = factory(None);
        let mut config = Config::default();
        let clients = factory.metered_clients(&mut config);
        assert!(config.meter.is_none() && config.model_totals.is_empty());
        assert!(clients.judge.unwrap().usage.is_none() && clients.jev.unwrap().tracer.is_none());
    }
}

#[cfg(test)]
mod front_artifact_tests {
    use super::*;

    fn call(front: Value) -> CallConfig {
        serde_json::from_value(json!({"persona_voice": "aura-2-thalia-en", "front": front}))
            .unwrap()
    }

    #[test]
    fn a_call_without_a_front_artifact_has_none() {
        let config: CallConfig =
            serde_json::from_value(json!({"persona_voice": "aura-2-thalia-en"})).unwrap();
        assert!(call_artifact(&config, &json!({})).is_none());
    }

    #[test]
    fn the_calls_artifact_is_the_source_of_the_gateways_words() {
        let artifact = call_artifact(
            &call(json!({"must_not_say": ["payment"], "beats": {"hold": ["One moment."]},
                         "tiers": {"lookup": ["Let me look into that for you."]}, "prompt": " You are {agent_name}. "})),
            &json!({"front_max_words": 12}),
        )
        .expect("the call's artifact");
        assert_eq!(artifact.beats["hold"], vec!["One moment."]);
        assert_eq!(
            artifact.tiers["lookup"],
            vec!["Let me look into that for you."]
        );
        assert_eq!(artifact.prompt, "You are {agent_name}.");
        assert!(artifact.rejected.is_empty());
    }

    #[test]
    fn a_pool_that_fails_the_guards_is_dropped_and_the_others_stay() {
        let artifact = call_artifact(
            &call(json!({"must_not_say": ["payment"],
                         "beats": {"hold": ["One moment."], "wait": ["Your payment is due."]}})),
            &json!({}),
        )
        .expect("the call's artifact");
        assert_eq!(artifact.beats.keys().collect::<Vec<_>>(), vec!["hold"]);
        assert_eq!(artifact.rejected, vec!["beats:wait"]);
    }
}
