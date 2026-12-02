"""Record the Python metering reference's answers for the Rust metering crate to replay.

Development-time tool only; Rust never loads Python. Runs the Python gateway's event builder
(voice-gateway/vogon/gateway/metering/events.py) over fixed inputs and writes
crates/metering/tests/python_cases.json, with the source hashes it was generated from.
Re-run after any change to the Python metering files:

    python3 tools/export_metering_cases.py
"""
import hashlib
import importlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REF = ROOT.parent / 'voice-gateway'
sys.path.insert(0, str(REF))
events = importlib.import_module('vogon.gateway.metering.events')

INSTANTS = [0.0, 1764590000.0, 1764590000.0005, 1764590000.9999996, 1764590000.1234565, 1764590059.9995,
            951782400.25, 4102444799.999, 1764590000.5]
ROUNDS = [(0.125, 2), (0.135, 2), (2.675, 2), (215.0005, 3), (1.0000000049999999, 8), (0.000123456785, 8),
          (61.0, 3), (59.9995, 3)]
EVENTS = [
    dict(source='voice-gateway', service='stt', session_id='call-1', customer_id='acme', workflow_id='acme/collections',
         phase='live', provider='deepgram', item='flux-general-en', start=1764590000.0, end=1764590216.5,
         quantity=215.0),
    dict(source='voice-gateway', service='tts', session_id='call-1', customer_id='acme', workflow_id='acme/collections',
         phase='live', provider='deepgram', item='aura-2-thalia-en', start=1764590000.0, end=1764590000.0,
         quantity=2354),
    dict(source='voice-gateway', service='telephony', session_id='call-9', customer_id='acme', workflow_id='acme',
         phase='live', provider='twilio', item='outbound_minute', start=1764589785.0, end=1764590000.0,
         quantity=215.0),
    dict(source='voice-gateway', service='llm', session_id='call-1', customer_id='acme', workflow_id='w', phase='live',
         provider='cerebras', item='gpt-oss-120b', task='barge_judge', start=1764590000.0, end=1764590060.0004,
         quantity=1640, tokens={'input': 1400, 'cached_input': 0, 'output': 240}),
    dict(source='voice-gateway', service='llm', session_id='call-1', customer_id='', workflow_id='w', phase='live',
         provider='openrouter', item='typesafe/jev', task='front_move', start=1764590029.58, end=1764590030.0,
         quantity=912, tokens={'input': 900, 'cached_input': 0, 'output': 12}, provider_reported_cost_usd=0.00031),
    dict(source='data-plane', service='messaging', session_id='call-1', customer_id='acme', workflow_id='acme/collections',
         phase='live', provider='twilio', item='sms_outbound', task='payment_link', start=1764590030.25,
         end=1764590030.25, quantity=2),
]
INVALID = [
    ('end before start', dict(EVENTS[0], start=1764590300.0)),
    ('unknown service', dict(EVENTS[0], service='fax')),
    ('unknown phase', dict(EVENTS[0], phase='later')),
    ('no session', dict(EVENTS[0], session_id='')),
    ('no provider', dict(EVENTS[0], provider='')),
    ('llm without tokens', dict(EVENTS[3], tokens=None)),
    ('quantity is not the token total', dict(EVENTS[3], quantity=1400)),
    ('tokens on a tts event', dict(EVENTS[1], tokens={'input': 1, 'cached_input': 0, 'output': 1})),
    ('a negative reported cost', dict(EVENTS[4], provider_reported_cost_usd=-1.0)),
]


def main():
    out = {'rfc3339': [{'epoch': t, 'text': events._rfc3339(t)} for t in INSTANTS],
           'round': [{'value': v, 'digits': d, 'rounded': round(v, d)} for v, d in ROUNDS],
           'events': [], 'invalid': []}
    for index, spec in enumerate(EVENTS):
        event = events.usage_event(**spec, event_id=f'case-{index}')
        out['events'].append({'inputs': spec, 'event_id': f'case-{index}', 'event': event})
    for label, spec in INVALID:
        try:
            events.usage_event(**spec, event_id='invalid')
            raise SystemExit(f'the Python reference accepted the invalid case {label!r}')
        except events.MeteringEventError:
            pass
        out['invalid'].append({'label': label, 'inputs': spec})
    out['sources'] = {str(p.relative_to(ROOT.parent)): hashlib.sha256(p.read_bytes()).hexdigest()
                      for p in [REF / 'vogon/gateway/metering/events.py',
                                REF / 'vogon/gateway/metering/metering_event.v2.schema.json']}
    target = ROOT / 'crates/metering/tests/python_cases.json'
    target.write_text(json.dumps(out, indent=2) + '\n')
    print(f'wrote {target.relative_to(ROOT)}: {sum(len(v) for v in out.values() if isinstance(v, list))} cases')


if __name__ == '__main__':
    main()
