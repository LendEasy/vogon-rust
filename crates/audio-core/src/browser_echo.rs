//! Server-side echo cancellation for browser (widget) calls, on the phone path's canceller.
//! A port of voice-gateway's `browser_echo.py` (2026-12-05); its module docstring is the design.
//!
//! Why: the widget sends the microphone while the agent speaks (full duplex, so the caller can barge in).
//! A browser's own echo canceller usually removes the agent's voice from that microphone, but not always
//! (a speakerphone, a laptop with its canceller off or failing). Measured on this gateway 2026-12-06 with
//! the agent's playback leaked back at -14 dB and no canceller on the browser path: speech-to-text
//! transcribed the agent's own words as the caller and the agent cut itself off ten times in 31 seconds.
//!
//! How: AecProcessor runs on 20 ms frames of 8 kHz mu-law with a reference FIFO it drains one frame per
//! inbound frame. Browser audio is paced to real time (engine::BrowserPlayout), as Twilio buffers phone
//! audio, so the reference is fed when a chunk is accounted on the playout clock. The agent's 24 kHz PCM
//! is resampled to 8 kHz for the reference; the caller's 16 kHz microphone is resampled to 8 kHz,
//! cancelled, and resampled back to 16 kHz for speech-to-text. Two measured differences from the phone:
//!
//! * ONE CONTINUOUS REFERENCE, placed on the microphone's own timeline (`mic_epoch`: the earliest arrival
//!   minus the stream position), so a line that starts after a gap is preceded by exactly the gap's
//!   silence and every line pairs with the microphone at the same phase.
//! * A REAL RESAMPLER: a windowed-sinc FIR (26.1 dB removed on a synthetic 24->16 kHz echo, against
//!   11.8 dB through audioop.ratecv's aliasing linear interpolator).
//!
//! The cancelled signal is phone-band. It is used only while the agent's audio is playing or within
//! ECHO_TAIL_SEC of it; otherwise speech-to-text gets the microphone as sent, full band. Every frame
//! still passes through the canceller so its alignment and filter keep learning.
use crate::aec::AecProcessor;
use crate::formats::AudioOps;
use pyo3::prelude::*;
use serde_json::{Value, json};

const MIC_RATE: f64 = 16_000.0;
const AEC_RATE: f64 = 8_000.0;
const MIC_FRAME_BYTES: usize = 640; // 20 ms of 16 kHz 16-bit mono
const AEC_FRAME_BYTES: usize = 320; // 20 ms of 8 kHz 16-bit mono (160 samples)
/// After the agent's audio stops, how long its echo can still be arriving: the canceller's filter tail
/// (400 ms) plus the browser's output and capture latency.
pub const ECHO_TAIL_SEC: f64 = 0.6;

/// Streaming rational resampler (up/down), windowed-sinc FIR (Kaiser, beta 8); int16 PCM in and out.
/// The same filter and stream arithmetic as browser_echo.py's `Resampler`.
pub struct Resampler {
    up: usize,
    down: usize,
    taps: Vec<f64>, // already reversed: out[i] = sum(stream[i + k] * taps[k])
    history: Vec<f64>,
    phase: i64, // next output's index in the upsampled stream
}

fn bessel_i0(x: f64) -> f64 {
    // power series; converges quickly for the Kaiser window's arguments (|x| <= 8)
    let (mut sum, mut term, half) = (1.0, 1.0, x / 2.0);
    for k in 1..64 {
        term *= (half / k as f64) * (half / k as f64);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new(up: usize, down: usize) -> Self {
        Self::with_taps(up, down, 24)
    }
    pub fn with_taps(up: usize, down: usize, taps_per_phase: usize) -> Self {
        let n = (taps_per_phase * up.max(down)) | 1;
        let cutoff = 0.5 / up.max(down) as f64 * 0.92; // of the upsampled rate
        let beta = 8.0;
        let filter: Vec<f64> = (0..n)
            .map(|i| {
                let k = i as f64 - (n - 1) as f64 / 2.0;
                let x = 2.0 * cutoff * k;
                let sinc = if x == 0.0 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let ratio = 2.0 * i as f64 / (n - 1) as f64 - 1.0;
                let window =
                    bessel_i0(beta * (1.0 - ratio * ratio).max(0.0).sqrt()) / bessel_i0(beta);
                2.0 * cutoff * sinc * window * up as f64
            })
            .collect();
        Self {
            up,
            down,
            taps: filter.into_iter().rev().collect(),
            history: vec![0.0; n - 1],
            phase: 0,
        }
    }

    pub fn process(&mut self, pcm: &[u8]) -> Vec<u8> {
        let samples = pcm.len() / 2;
        if samples == 0 {
            return vec![];
        }
        let upsampled_len = samples * self.up;
        let n = self.taps.len();
        let mut stream = Vec::with_capacity(self.history.len() + upsampled_len);
        stream.extend_from_slice(&self.history);
        stream.resize(self.history.len() + upsampled_len, 0.0);
        for (index, pair) in pcm.as_chunks::<2>().0.iter().enumerate() {
            stream[n - 1 + index * self.up] = i16::from_le_bytes(*pair) as f64;
        }
        let mut out = Vec::new();
        let mut pick = self.phase;
        let mut last = None;
        while pick < upsampled_len as i64 {
            let start = pick as usize;
            let value: f64 = stream[start..start + n]
                .iter()
                .zip(&self.taps)
                .map(|(sample, tap)| sample * tap)
                .sum();
            let clipped = value.round_ties_even().clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&clipped.to_le_bytes());
            last = Some(pick);
            pick += self.down as i64;
        }
        self.phase = match last {
            Some(pick) => pick + self.down as i64 - upsampled_len as i64,
            None => self.phase - upsampled_len as i64,
        };
        self.history = stream[stream.len() - (n - 1)..].to_vec();
        out
    }
}

/// One call's canceller. Owned by the call's audio worker (one thread, holding the interpreter).
pub struct BrowserEcho {
    aec: AecProcessor,
    ops: AudioOps,
    mic_buf: Vec<u8>,
    ref_buf: Vec<u8>,
    down: Resampler,     // microphone 16 kHz -> 8 kHz
    up: Resampler,       // cancelled 8 kHz -> 16 kHz
    ref_down: Resampler, // agent 24 kHz -> 8 kHz
    echo_until: f64,     // echo may be arriving until then (the session clock's seconds)
    // the continuous reference, in 8 kHz samples of the microphone's stream
    mic_frames: i64,
    mic_epoch: Option<f64>,
    ref_pos: i64,
    last_end: f64,
    // this line, while echo was possible: what came in, what went out
    raw_power: f64,
    clean_power: f64,
    echo_frames: usize,
}

impl BrowserEcho {
    pub fn new(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            aec: AecProcessor::new(py)?,
            ops: AudioOps::new(py)?,
            mic_buf: vec![],
            ref_buf: vec![],
            down: Resampler::new(1, 2),
            up: Resampler::new(2, 1),
            ref_down: Resampler::new(1, 3),
            echo_until: 0.0,
            mic_frames: 0,
            mic_epoch: None,
            ref_pos: 0,
            last_end: 0.0,
            raw_power: 0.0,
            clean_power: 0.0,
            echo_frames: 0,
        })
    }

    fn queue_reference(&mut self, py: Python<'_>, pcm8: &[u8]) -> PyResult<()> {
        self.ref_buf.extend_from_slice(pcm8);
        self.ref_pos += (pcm8.len() / 2) as i64;
        while self.ref_buf.len() >= AEC_FRAME_BYTES {
            let frame: Vec<u8> = self.ref_buf.drain(..AEC_FRAME_BYTES).collect();
            let mulaw = self.ops.lin2ulaw(py, &frame, 2)?;
            self.aec.feed_reference(py, mulaw.as_bytes());
        }
        Ok(())
    }

    /// The agent's audio as the browser will play it (24 kHz PCM16), accounted on the playout clock:
    /// it plays from `playout_start` to `playout_end`. After a gap the start places the line on the
    /// microphone's timeline.
    pub fn reference(
        &mut self,
        py: Python<'_>,
        pcm24: &[u8],
        playout_start: f64,
        playout_end: f64,
    ) -> PyResult<()> {
        let consumed = self.mic_frames * AEC_FRAME_BYTES as i64 / 2;
        if self.ref_pos < consumed {
            // ran dry: what is queued was due already
            self.ref_buf.clear();
            self.ref_pos = consumed;
        }
        // Any start later than the last audio's end is a gap (between lines, a held first chunk, an
        // underrun): place it on the microphone's timeline. A contiguous chunk is simply appended.
        if let Some(epoch) = self.mic_epoch
            && playout_start > self.last_end + 0.002
        {
            let gap = ((playout_start - epoch) * AEC_RATE).round() as i64 - self.ref_pos;
            if 0 < gap && gap < AEC_RATE as i64 {
                // at most a second: anything else is a clock fault
                self.queue_reference(py, &vec![0u8; gap as usize * 2])?;
            }
        }
        let pcm8 = self.ref_down.process(pcm24);
        self.queue_reference(py, &pcm8)?;
        self.last_end = playout_end;
        self.echo_until = self.echo_until.max(playout_end + ECHO_TAIL_SEC);
        Ok(())
    }

    /// The browser threw its queued audio away (a barge-in): it will never play, so it leaves the
    /// reference too, or the next playout's reference lags the real audio.
    pub fn discard(&mut self, now: f64) {
        self.aec.discard_reference_keeping_alignment();
        self.ref_buf.clear();
        self.ref_pos = self.mic_frames * AEC_FRAME_BYTES as i64 / 2;
        self.last_end = 0.0; // the next line starts after a gap, whenever it comes
        self.echo_until = self.echo_until.min(now + ECHO_TAIL_SEC);
    }

    /// Microphone audio in (16 kHz PCM16, any length) at `now`; what speech-to-text should get.
    pub fn process(&mut self, py: Python<'_>, pcm16: &[u8], now: f64) -> PyResult<Vec<u8>> {
        self.mic_buf.extend_from_slice(pcm16);
        let mut out = Vec::with_capacity(self.mic_buf.len());
        while self.mic_buf.len() >= MIC_FRAME_BYTES {
            let frame: Vec<u8> = self.mic_buf.drain(..MIC_FRAME_BYTES).collect();
            self.mic_frames += 1;
            // the frame ENDS at stream position mic_frames x 20 ms and arrived by `now`
            let epoch = now - self.mic_frames as f64 * (MIC_FRAME_BYTES / 2) as f64 / MIC_RATE;
            self.mic_epoch = Some(self.mic_epoch.map_or(epoch, |known| known.min(epoch)));
            if !self.ref_buf.is_empty() && self.aec.queued_references() == 0 {
                // the last partial frame of a playout nothing followed: due now, padded with silence
                let pad = vec![0u8; AEC_FRAME_BYTES - self.ref_buf.len()];
                self.queue_reference(py, &pad)?;
            }
            let mut pcm8 = self.down.process(&frame);
            pcm8.resize(AEC_FRAME_BYTES, 0);
            let near = self.ops.lin2ulaw(py, &pcm8, 2)?;
            let cleaned = self.aec.process(py, near.as_bytes())?;
            let clean8 = self
                .ops
                .ulaw2lin(py, cleaned.as_bytes(), 2)?
                .as_bytes()
                .to_vec();
            let mut clean16 = self.up.process(&clean8);
            if now < self.echo_until {
                clean16.resize(MIC_FRAME_BYTES, 0);
                out.extend_from_slice(&clean16);
                let raw = self.ops.rms(py, &pcm8, 2)? as f64;
                let clean = self.ops.rms(py, &clean8, 2)? as f64;
                self.raw_power += raw * raw;
                self.clean_power += clean * clean;
                self.echo_frames += 1;
            } else {
                out.extend_from_slice(&frame);
            }
        }
        Ok(out)
    }

    /// How much this line's echo window was reduced, in dB (None under ten frames); resets for the
    /// next line. Includes any caller speech over the line, so it is a floor on the echo removed.
    pub fn report_line(&mut self) -> Value {
        let reduction = (self.echo_frames >= 10 && self.clean_power > 0.0)
            .then(|| 10.0 * (self.raw_power.max(1.0) / self.clean_power).log10());
        let report = json!({"frames":self.echo_frames,"reduced_db":reduction,
            "ref_queued_frames":self.aec.queued_references(),"delay_frames":self.aec.delay(),
            "converged":self.aec.is_converged()});
        self.raw_power = 0.0;
        self.clean_power = 0.0;
        self.echo_frames = 0;
        report
    }

    /// Echo may still be arriving at `now`.
    pub fn echo_possible(&self, now: f64) -> bool {
        now < self.echo_until
    }
}

#[cfg(test)]
mod tests {
    //! The Python gateway's measurements (voice-gateway/tests/test_widget_full_duplex.py), on this port.
    use super::*;

    /// Band-limited noise with a syllable-rate envelope: enough like speech for the canceller.
    fn speechlike(seconds: f64, rate: usize, seed: u64) -> Vec<f64> {
        let mut state = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let mut uniform = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let samples = (seconds * rate as f64) as usize;
        let white: Vec<f64> = (0..samples)
            .map(|_| {
                (-2.0 * uniform().ln()).sqrt() * (2.0 * std::f64::consts::PI * uniform()).cos()
            })
            .collect();
        let smoothed: Vec<f64> = (0..samples)
            .map(|i| {
                white[i.saturating_sub(3)..(i + 3).min(samples)]
                    .iter()
                    .sum::<f64>()
                    / 6.0
            })
            .collect();
        let peak = smoothed
            .iter()
            .fold(0.0f64, |peak, value| peak.max(value.abs()));
        smoothed
            .iter()
            .enumerate()
            .map(|(i, value)| {
                let envelope =
                    0.55 + 0.45 * (2.0 * std::f64::consts::PI * 4.0 * i as f64 / rate as f64).sin();
                value / peak * envelope * 9000.0
            })
            .collect()
    }
    fn pcm(samples: &[f64]) -> Vec<u8> {
        samples
            .iter()
            .flat_map(|value| (value.round().clamp(-32768.0, 32767.0) as i16).to_le_bytes())
            .collect()
    }
    fn power(bytes: &[u8]) -> f64 {
        let samples: Vec<f64> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair) as f64)
            .collect();
        samples.iter().map(|value| value * value).sum::<f64>() / samples.len().max(1) as f64
    }

    #[test]
    fn the_resampler_keeps_a_tone_in_band_and_its_length() {
        // a 1 kHz tone at 24 kHz, down to 8 kHz: one third of the samples, same amplitude once settled
        let tone: Vec<f64> = (0..24_000)
            .map(|i| 10_000.0 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 24_000.0).sin())
            .collect();
        let mut resampler = Resampler::new(1, 3);
        let mut out = vec![];
        for chunk in pcm(&tone).chunks(960) {
            out.extend(resampler.process(chunk));
        }
        assert_eq!(out.len() / 2, 8_000);
        let settled = &out[2_000..];
        let rms = power(settled).sqrt();
        assert!((rms - 10_000.0 / 2f64.sqrt()).abs() < 150.0, "rms {rms}");
    }

    #[test]
    fn the_agents_echo_is_cancelled_out_of_the_microphone() {
        Python::attach(|py| {
            let mut echo = BrowserEcho::new(py).expect("speexdsp and numpy");
            let agent = speechlike(6.0, 24_000, 1);
            // the browser plays the agent (24 kHz); the microphone hears it 60 ms later, at -14 dB, at 16 kHz
            let played16: Vec<f64> = (0..agent.len() * 2 / 3)
                .map(|i| {
                    let position = i as f64 * 1.5;
                    let low = position.floor() as usize;
                    let fraction = position - low as f64;
                    agent[low] * (1.0 - fraction)
                        + agent.get(low + 1).copied().unwrap_or(0.0) * fraction
                })
                .collect();
            let lag = (0.06 * 16_000.0) as usize;
            let mic: Vec<f64> = (0..played16.len())
                .map(|i| {
                    if i < lag {
                        0.0
                    } else {
                        played16[i - lag] * 0.2
                    }
                })
                .collect();
            let (mut raw, mut clean) = (vec![], vec![]);
            for i in 0..played16.len() / 320 {
                echo.reference(py, &pcm(&agent[i * 480..(i + 1) * 480]), 0.0, 10.0)
                    .unwrap();
                let near = pcm(&mic[i * 320..(i + 1) * 320]);
                let out = echo.process(py, &near, 0.0).unwrap();
                if i >= 150 {
                    raw.push(power(&near).sqrt());
                    clean.push(power(&out).sqrt());
                }
            }
            let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
            let reduction = 20.0 * (mean(&raw) / mean(&clean).max(1.0)).log10();
            eprintln!("steady echo removed: {reduction:.1} dB");
            assert!(echo.report_line()["converged"] == json!(true));
            assert!(reduction >= 10.0, "{reduction}");
        });
    }

    #[test]
    fn with_no_agent_audio_the_microphone_passes_through_full_band() {
        Python::attach(|py| {
            let mut echo = BrowserEcho::new(py).expect("speexdsp and numpy");
            let mic = pcm(&speechlike(0.2, 16_000, 2));
            let whole = mic.len() / 640 * 640;
            assert_eq!(echo.process(py, &mic, 1.0).unwrap(), mic[..whole]);
        });
    }

    /// dB of echo removed in the SECOND line's first second. The microphone is one continuous 16 kHz
    /// stream (frame k ends at (k+1) x 20 ms and arrives 15 ms later); the browser plays each line from
    /// its start time; the room returns it 80 ms later at -14 dB.
    fn two_lines_on_one_clock(py: Python<'_>, second_start: f64) -> f64 {
        let mut echo = BrowserEcho::new(py).expect("speexdsp and numpy");
        let lines = [
            (0.30, speechlike(4.0, 24_000, 11)),
            (second_start, speechlike(3.0, 24_000, 12)),
        ];
        let total = second_start + 3.5;
        let mut timeline24 = vec![0.0; (total * 24_000.0) as usize];
        for (start, line) in &lines {
            let at = (start * 24_000.0).round() as usize;
            timeline24[at..at + line.len()].copy_from_slice(line);
        }
        let played16 = Resampler::with_taps(2, 3, 24).process(&pcm(&timeline24));
        let played16: Vec<f64> = played16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair) as f64)
            .collect();
        let lag = (0.08 * 16_000.0) as usize;
        let mic: Vec<f64> = (0..played16.len())
            .map(|i| {
                if i < lag {
                    0.0
                } else {
                    played16[i - lag] * 0.2
                }
            })
            .collect();
        let (mut fed, mut raw, mut clean) = ([false; 2], vec![], vec![]);
        for k in 0..mic.len() / 320 {
            let arrival = (k + 1) as f64 * 0.02 + 0.015;
            for (n, (start, line)) in lines.iter().enumerate() {
                if !fed[n] && *start <= arrival {
                    fed[n] = true;
                    echo.reference(py, &pcm(line), *start, start + line.len() as f64 / 24_000.0)
                        .unwrap();
                }
            }
            let near = pcm(&mic[k * 320..(k + 1) * 320]);
            let out = echo.process(py, &near, arrival).unwrap();
            let t = k as f64 * 0.02;
            if second_start + 0.1 <= t && t < second_start + 1.1 {
                raw.push(power(&near));
                clean.push(power(&out));
            }
        }
        let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
        10.0 * (mean(&raw) / mean(&clean).max(1.0)).log10()
    }

    #[test]
    fn a_line_after_a_gap_is_cancelled_from_its_first_word() {
        // live call e25256d6 (Python gateway): every line re-anchored a coin-flip frame off. With the
        // reference continuous on the microphone's timeline, any sub-frame phase is cancelled at once.
        Python::attach(|py| {
            for second_start in [6.007, 6.013, 6.019] {
                let reduction = two_lines_on_one_clock(py, second_start);
                eprintln!("second line at {second_start}: {reduction:.1} dB");
                assert!(reduction >= 15.0, "{second_start}: {reduction}");
            }
        });
    }
}
