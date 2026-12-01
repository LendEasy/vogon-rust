# Metering

What a call USES at the paid providers the gateway drives, written as one event per metered
quantity to one metering log. The gateway never prices usage: the application's billing worker
prices each call's events after it ends, from the one rate card it keeps. A port of the Python
gateway's `vogon/gateway/metering`, which is the reference for the event format.

| file | role |
|---|---|
| `metering_event.v2.schema.json` | the event format as a JSON Schema; byte-identical to the Python copies |
| `src/events.rs` | builds and validates one event |
| `src/log.rs` | the writer of the one metering file |
| `src/lib.rs` | `Meter` (the process's log), `CallMeter` (one call), `ModelTotals` (per-call model-call totals) |

## Format

CloudEvents 1.0, JSON event format, one event per line: the envelope usage-metering systems
ingest (OpenMeter takes these lines unchanged; `subject` is the customer, its convention).
`type` is `metering.llm`, `metering.stt`, `metering.tts` or `metering.telephony`; `source` is
`voice-gateway`. Every event's `data` has the same keys: `session_id` (the call id),
`customer_id` (the tenant, which is the application's owner_id), `workflow_id` (`{tenant}/{route}`),
`phase`, `service`, `provider`, `item`, `task`, `start_time`, `end_time`, `duration_ms`
(computed from the two), `quantity`, `unit`, `tokens` (model calls only) and
`provider_reported_cost_usd` (the cost OpenRouter reports for a Jev call, as measured; `null`
otherwise). Units are fixed per class: `s` for time used, `{token}` for model calls, `{character}`
for speech synthesis. A phone leg's quantity is the seconds connected; billing applies Twilio's
rounding to whole minutes.

## What the gateway meters

| quantity | measured where | interval |
|---|---|---|
| STT seconds | bytes the Deepgram socket acknowledged (transport `Session`), over the encoding's byte rate | the call |
| TTS characters | every request the provider accepted, retries included, as Unicode code points | the call |
| media stream | Twilio's `start` event to `Session::close` | the stream |
| barge judge, front model's generation | the Cerebras responses' usage, totalled per call (`ModelTotals`) | the call |
| Jev decisions (front move, line detector) | each traced decision, with the cost OpenRouter reported | the request |
| transfer lines | every persona render request sent (escalation `Manager`), retries included | the request |
| call leg | Twilio's completed status: `CallDuration`, outbound or inbound by `Direction` | `CallDuration` before the callback |
| agent leg, conference participants | the agent leg's completed status; hold and connect times of the transfer | the leg / hold or connect to its end |

## Rules

- **Quantities only.** No rate card, no price, no billed quantity: pricing is the billing
  worker's, after the call ends.
- **Metering never ends a call.** A failed write is logged (`metering_failed`); a Twilio callback
  answers as it would have, so Twilio never retries one and meters a leg twice.
- **No blocking.** `MeteringLog::write` validates and queues; one writer thread appends each line
  with a single `write` on an `O_APPEND` descriptor, so the Rust gateway and the Python services
  can share one file without interleaving lines. Shutdown flushes the queue; lines still queued
  when the process is killed are lost.

## Differences from the Python gateway

- TTS characters are counted when the provider accepts a request; Python counts when the request
  starts. A request the provider refuses is not counted.
- Transfer lines are metered per render request sent (a retry is counted again); Python counts the
  lines' characters once when the transfer is prepared.

## Validation

`tools/export_metering_cases.py` runs the Python reference over fixed inputs and records its
answers in `tests/python_cases.json` (with the source files' hashes); `tests/parity.rs` replays
them: every timestamp, rounding and whole event must match, and every event Python refuses must be
refused. The same test fails when the schema differs from the Python copy or the cases are older
than the Python files. `tests/meter.rs` covers the per-call helpers and four writers appending to
one file. Re-run the export after any change to the Python metering format.
