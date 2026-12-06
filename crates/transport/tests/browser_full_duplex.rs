//! The widget, full duplex (ported from the Python gateway's voice_transport.py, 2026-12-05): the playout
//! window lasts until the last audio sent has played, and a barge-in anywhere in it stops the line.
//!
//! Live widget calls on the Python gateway: the agent's audio was sent faster than real time and "playing"
//! ended with the stream, so a caller who spoke over the second half of a long line was never heard (call
//! 2e0a41ea: 15.8 s of agent audio over "Okay, stop, I get it.").
use vogon_speech_providers::stt::Transcript;
use vogon_transport::engine::{Action, BROWSER_BYTES_PER_SEC, Engine, Mode};

fn engine(now: f64) -> Engine {
    Engine::new(
        Mode::Browser,
        Default::default(),
        Default::default(),
        Default::default(),
        now,
    )
}

fn interim(text: &str) -> Transcript {
    Transcript::Interim {
        text: text.into(),
        confidence: 0.9,
    }
}

fn cancels(engine: &mut Engine) -> usize {
    engine
        .actions
        .drain(..)
        .filter(|action| matches!(action, Action::Cancel))
        .count()
}

/// One second of audio, sent at `now` as two chunks; the stream then ends.
fn play_one_second(engine: &mut Engine, text: &str, now: f64) {
    engine.begin("r1".into(), text.into(), false, false, now);
    let half = (BROWSER_BYTES_PER_SEC / 2.0) as usize;
    engine.browser.sent(&vec![0u8; half], true, now);
    engine.browser.sent(&vec![0u8; half], false, now);
    engine.playing = false; // the stream ended; its audio is still playing
}

#[test]
fn a_lines_first_chunk_plays_only_once_the_second_is_sent() {
    let mut engine = engine(10.0);
    engine.begin("r1".into(), "a line".into(), false, false, 10.0);
    engine.browser.sent(&vec![0u8; 24_000], true, 10.0);
    assert_eq!(
        engine.browser.until, 10.0,
        "held: the widget waits for its second chunk"
    );
    engine.browser.sent(&vec![0u8; 24_000], false, 10.3);
    assert!(
        (engine.browser.until - 11.3).abs() < 1e-9,
        "both play from the second chunk's send"
    );
}

#[test]
fn a_held_first_chunk_plays_when_the_stream_ends() {
    let mut engine = engine(10.0);
    engine.begin("r1".into(), "short".into(), false, false, 10.0);
    engine.browser.sent(&vec![0u8; 24_000], true, 10.0);
    let _ = engine.browser.release_held(10.2);
    assert!((engine.browser.until - 10.7).abs() < 1e-9);
}

#[test]
fn a_barge_in_on_the_tail_after_the_stream_ended_is_still_a_barge_in() {
    let mut engine = engine(10.0);
    play_one_second(&mut engine, "Your payment is due on the fifth.", 10.0);
    engine.transcript(interim("wait"), None, 10.6);
    assert_eq!(cancels(&mut engine), 1, "inside the playout window");
    engine.transcript(interim("an answer"), None, 11.2);
    assert_eq!(
        cancels(&mut engine),
        0,
        "after it: the caller's turn, not a barge-in"
    );
}

#[test]
fn the_widgets_playback_ended_closes_the_window() {
    let mut engine = engine(10.0);
    play_one_second(&mut engine, "a line", 10.0);
    engine.browser_playback_report("r1", 10.4);
    engine.transcript(interim("hello"), None, 10.5);
    assert_eq!(cancels(&mut engine), 0);
}
