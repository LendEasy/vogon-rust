//! Twilio's callbacks meter the phone legs it bills, into the one metering log: the call's own
//! leg from its completed status (`CallDuration`, in seconds; billing rounds it) and a transfer's agent
//! leg. A metering problem never changes the callback's answer.
mod support;
use serde_json::{Value, json};
use support::{Gateway, config, metering_log};
use vogon_service::{record::Record, store::Change};

async fn seed(gateway: &Gateway, call_id: &str, route: &str, provider: &str) {
    let record = Record::decode(
        &json!({"tenant":"acme","call_id":call_id,"session_token":format!("{call_id}-token"),
                                        "mode":"twilio","route":route})
        .to_string(),
    )
    .unwrap();
    gateway.service.store.create(record).await.unwrap();
    gateway
        .service
        .store
        .change(
            ("acme".into(), call_id.into()),
            Change::Provider(provider.into()),
        )
        .await
        .unwrap();
}
fn events_of(gateway: &Gateway, call_id: &str) -> Vec<Value> {
    gateway.service.meter.log.flush();
    vogon_metering::log::read(&metering_log())
        .into_iter()
        .filter(|e| e["data"]["session_id"] == call_id)
        .map(|e| e["data"].clone())
        .collect()
}

#[tokio::test]
async fn a_completed_call_is_metered_from_twilios_call_duration() {
    let gateway = Gateway::start(config()).await;
    seed(&gateway, "metered-out", "collections", "CA-out").await;
    seed(&gateway, "metered-in", "", "CA-in").await;
    let client = reqwest::Client::new();
    for form in [
        vec![("CallSid", "CA-out"), ("CallStatus", "in-progress")],
        vec![
            ("CallSid", "CA-out"),
            ("CallStatus", "completed"),
            ("CallDuration", "215"),
            ("Direction", "outbound-api"),
        ],
        vec![
            ("CallSid", "CA-in"),
            ("CallStatus", "completed"),
            ("CallDuration", "30"),
            ("Direction", "inbound"),
        ],
    ] {
        let response = client
            .post(format!("{}/v1/twilio/status", gateway.url))
            .form(&form)
            .send()
            .await
            .unwrap();
        assert_eq!(response.json::<Value>().await.unwrap()["ok"], true);
    }
    let out = events_of(&gateway, "metered-out");
    assert_eq!(out.len(), 1, "only the completed status meters the leg");
    let leg = &out[0];
    assert_eq!(
        (leg["customer_id"].as_str(), leg["workflow_id"].as_str()),
        (Some("acme"), Some("acme/collections"))
    );
    // the seconds Twilio reported; billing rounds them to whole minutes when it prices the leg
    assert_eq!(
        (
            leg["item"].as_str(),
            leg["quantity"].as_f64(),
            leg["unit"].as_str()
        ),
        (Some("outbound_minute"), Some(215.0), Some("s"))
    );
    assert_eq!(leg["duration_ms"], 215_000);
    assert!(
        leg.get("cost_usd").is_none(),
        "metering records usage, never a price"
    );
    let inbound = &events_of(&gateway, "metered-in")[0];
    assert_eq!(
        (
            inbound["item"].as_str(),
            inbound["quantity"].as_f64(),
            inbound["workflow_id"].as_str()
        ),
        (Some("inbound_local_minute"), Some(30.0), Some("acme"))
    );
}

#[tokio::test]
async fn an_unreadable_call_duration_still_answers_twilio() {
    let gateway = Gateway::start(config()).await;
    seed(&gateway, "metered-bad", "", "CA-bad").await;
    let response = reqwest::Client::new()
        .post(format!("{}/v1/twilio/status", gateway.url))
        .form(&[
            ("CallSid", "CA-bad"),
            ("CallStatus", "completed"),
            ("CallDuration", "soon"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let leg = &events_of(&gateway, "metered-bad")[0];
    assert_eq!(leg["quantity"].as_f64(), Some(0.0));
}

#[tokio::test]
async fn a_completed_agent_leg_is_metered_under_the_callers_call() {
    let gateway = Gateway::start(config()).await;
    seed(
        &gateway,
        "metered-transfer",
        "collections",
        "CA-caller-metered",
    )
    .await;
    let client = reqwest::Client::new();
    let path = "/v1/escalation/agent-status/CA-caller-metered?attempt=0";
    let response = client
        .post(format!("{}{path}", gateway.url))
        .form(&[
            ("CallSid", "CA-agent"),
            ("CallStatus", "completed"),
            ("CallDuration", "125"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"status":"ignored"})
    );
    let legs = events_of(&gateway, "metered-transfer");
    // no transfer connected: the agent's own leg only, no conference participants
    assert_eq!(legs.len(), 1);
    assert_eq!(
        (
            legs[0]["item"].as_str(),
            legs[0]["quantity"].as_f64(),
            legs[0]["workflow_id"].as_str()
        ),
        (
            Some("outbound_minute"),
            Some(125.0),
            Some("acme/collections")
        )
    );
    let ringing = client
        .post(format!("{}{path}", gateway.url))
        .form(&[("CallSid", "CA-agent"), ("CallStatus", "ringing")])
        .send()
        .await
        .unwrap();
    assert_eq!(ringing.status(), 200);
    assert_eq!(
        events_of(&gateway, "metered-transfer").len(),
        1,
        "a ringing leg meters nothing"
    );
}
