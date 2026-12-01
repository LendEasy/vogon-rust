# Metering

What a call spends at the paid providers the gateway drives, priced from the rate card and
written as one event per metered quantity to one metering log. A port of the Python gateway's
`vogon/gateway/metering`, which is the reference for the card, the pricing and the event format.

| file | role |
|---|---|
| `rate_cards.yaml` | the rate card, versioned; byte-identical to the Python services' copies |
| `metering_event.v1.schema.json` | the event format as a JSON Schema; byte-identical copy |
| `src/rate_card.rs` | loads and validates the card; prices tokens, audio seconds, characters, phone legs |
| `src/events.rs` | builds and validates one event |
| `src/log.rs` | the writer of the one metering file |
| `src/lib.rs` | `Meter` (process: card and log), `CallMeter` (one call), `ModelTotals` (per-call model-call totals) |

## Format

CloudEvents 1.0, JSON event format, one event per line: the envelope usage-metering systems
ingest (OpenMeter takes these lines unchanged; `subject` is the customer, its convention).
`type` is `metering.llm`, `metering.stt`, `metering.tts` or `metering.telephony`; `source` is
`voice-gateway`. Every event's `data` has the same keys: `session_id` (the call id),
`customer_id` (the tenant, which is the application's owner_id), `workflow_id` (`{tenant}/{route}`),
`phase`, `service`, `provider`, `item`, `task`, `start_time`, `end_time`, `duration_ms`
(computed from the two), `quantity`, `unit`, `billed_quantity`, `tokens` (model calls only),
`cost_usd`, `currency`, `pricing` and `rate_card` (the card version). Units are fixed per class:
`s` for time used, `{token}` for model calls, `{character}` for speech synthesis.

## What the gateway meters

| quantity | measured where | interval |
|---|---|---|
| STT seconds | bytes the Deepgram socket acknowledged (transport `Session`), over the encoding's byte rate | the call |
| TTS characters | every request the provider accepted, retries included, as Unicode code points | the call |
| media stream | Twilio's `start` event to `Session::close` | the stream |
| barge judge, front model's generation | the Cerebras responses' usage, totalled per call (`ModelTotals`) | the call |
| Jev decisions (front move, line detector) | each traced decision, at the cost OpenRouter reported | the request |
| transfer lines | every persona render request sent (escalation `Manager`), retries included | the request |
| call leg | Twilio's completed status: `CallDuration`, outbound or inbound by `Direction` | `CallDuration` before the callback |
| agent leg, conference participants | the agent leg's completed status; hold and connect times of the transfer | the leg / hold or connect to its end |

## Rules

- **One price.** Each quantity is priced once from the card; nothing is re-priced later.
- **Never a default price.** A model or voice with no entry is written `unpriced` at cost 0 and
  logged as an error. A missing or malformed card stops the service at startup.
- **Metering never ends a call.** A failed write is logged (`metering_failed`); a Twilio callback
  answers as it would have, so Twilio never retries one and meters a leg twice.
- **No blocking.** `MeteringLog::write` validates and queues; one writer thread appends each line
  with a single `write` on an `O_APPEND` descriptor, so the Rust gateway and the Python services
  can share one file without interleaving lines. Shutdown flushes the queue; lines still queued
  when the process is killed are lost.

## Differences from the Python gateway

- TTS characters are counted when the provider accepts a request; Python counts when the request
  starts. A request the provider refuses is not billed.
- Transfer lines are metered per render request sent (a retry is billed again); Python counts the
  lines' characters once when the transfer is prepared.
- The front model's Jev move and the line detector are written per decision, as in Python; the
  Rust front model also makes its own Cerebras generation calls (`front_generate`), totalled per
  call like the Python gateway's front model.

## Validation

`tools/export_metering_cases.py` runs the Python reference over fixed inputs and records its
answers in `tests/python_cases.json` (with the source files' hashes); `tests/parity.rs` replays
them: every price, billed minutes, timestamp, rounding and whole event must match, and every event
Python refuses must be refused. The same test fails when the shared files differ from the Python
copies or the cases are older than the Python files. `tests/meter.rs` covers the per-call helpers
and four writers appending to one file. Re-run the export after any change to the Python metering.
