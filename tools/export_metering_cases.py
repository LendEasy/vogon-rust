"""Record the Python metering reference's answers for the Rust metering crate to replay.

Development-time tool only; Rust never loads Python. Runs the Python gateway's rate card and
event builder (voice-gateway/vogon/gateway/metering) over fixed inputs and writes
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
# the package's rate_card() function shadows the module's name: import the modules themselves
events = importlib.import_module('vogon.gateway.metering.events')
rate_card = importlib.import_module('vogon.gateway.metering.rate_card')

CARD = rate_card.load(REF / 'vogon/gateway/metering/rate_cards.yaml')


def price_json(price):
    return {'cost_usd': price.cost_usd, 'pricing': price.pricing, 'version': price.version, 'entry': price.entry}


TOKENS = [
    ('fireworks', 'accounts/fireworks/models/deepseek-v4p1-flash-1017', 69000, 68750, 400, None),
    ('fireworks', 'accounts/fireworks/routers/deepseek-v4p1-flash-1017-ultrafast', 69000, 68750, 400, None),
    ('fireworks', 'accounts/fireworks/models/muse-glimmer-30b#accounts/ullas-sankhla/deployments/abc', 5000, 0, 50, None),
    ('fireworks', 'accounts/ullas-sankhla/models/ft-7', 5000, 0, 50, None),
    ('cerebras', 'gpt-oss-120b', 1400, 0, 240, None),
    ('cerebras', 'gpt-oss-120b', 1400, 2000, 240, None),
    ('cerebras', 'qwen-3.8-27b', 3000, 2400, 60, None),
    ('openai', 'gpt-6.1-sol', 20000, 8000, 1500, None),
    ('openrouter', 'typesafe/jev', 900, 0, 12, 0.00031),
    ('openrouter', 'typesafe/jev', 900, 0, 12, None),
    ('local', 'anything', 900, 0, 12, None),
    ('cerebras', 'brand-new-model', 900, 0, 12, None),
    ('nobody', 'gpt-oss-120b', 900, 0, 12, None),
]
AUDIO = [('deepgram', 'flux-general-en', 215.0), ('deepgram', 'flux-general-en', 0.02),
         ('deepgram', 'nova-9', 60.0), ('deepgram', 'flux-general-en', -3.0)]
CHARACTERS = [('deepgram', 'aura-2-thalia-en', 2354), ('deepgram', 'flux-sky-en', 1000),
              ('deepgram', 'orpheus-1', 100), ('deepgram', 'aura-2-thalia-en', 0)]
PHONE = [('twilio', item, seconds) for item in ('outbound_minute', 'inbound_local_minute', 'media_stream_minute',
                                                'conference_participant_minute', 'fax_minute')
         for seconds in (0.0, 1.0, 59.9, 60.0, 61.0, 215.0, 3600.4)] + [('vonage', 'outbound_minute', 60.0)]
INSTANTS = [0.0, 1764590000.0, 1764590000.0005, 1764590000.9999996, 1764590000.1234565, 1764590059.9995,
            951782400.25, 4102444799.999, 1764590000.5]
ROUNDS = [(0.125, 2), (0.135, 2), (2.675, 2), (215.0005, 3), (1.0000000049999999, 8), (0.000123456785, 8),
          (61.0, 3), (59.9995, 3)]
EVENTS = [
    dict(source='voice-gateway', service='stt', session_id='call-1', customer_id='acme', workflow_id='acme/collections',
         phase='live', provider='deepgram', item='flux-general-en', start=1764590000.0, end=1764590216.5,
         quantity=215.0, price=('audio', 'deepgram', 'flux-general-en', 215.0)),
    dict(source='voice-gateway', service='tts', session_id='call-1', customer_id='acme', workflow_id='acme/collections',
         phase='live', provider='deepgram', item='aura-2-thalia-en', start=1764590000.0, end=1764590000.0,
         quantity=2354, price=('characters', 'deepgram', 'aura-2-thalia-en', 2354)),
    dict(source='voice-gateway', service='telephony', session_id='call-9', customer_id='acme', workflow_id='acme',
         phase='live', provider='twilio', item='outbound_minute', start=1764589785.0, end=1764590000.0,
         quantity=215.0, billed_quantity=240.0, price=('phone', 'twilio', 'outbound_minute', 215.0)),
    dict(source='voice-gateway', service='llm', session_id='call-1', customer_id='acme', workflow_id='w', phase='live',
         provider='cerebras', item='gpt-oss-120b', task='barge_judge', start=1764590000.0, end=1764590060.0004,
         quantity=1640, tokens={'input': 1400, 'cached_input': 0, 'output': 240},
         price=('tokens', 'cerebras', 'gpt-oss-120b', 1400, 0, 240, None)),
    dict(source='voice-gateway', service='llm', session_id='call-1', customer_id='', workflow_id='w', phase='live',
         provider='openrouter', item='typesafe/jev', task='front_move', start=1764590029.58, end=1764590030.0,
         quantity=912, tokens={'input': 900, 'cached_input': 0, 'output': 12},
         price=('tokens', 'openrouter', 'typesafe/jev', 900, 0, 12, 0.00031)),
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
]


def priced(spec):
    kind, *args = spec
    if kind == 'audio':
        return CARD.audio_seconds(*args)
    if kind == 'characters':
        return CARD.characters(*args)
    if kind == 'phone':
        return CARD.telephony(*args)
    provider, model, input_tokens, cached, output, reported = args
    return CARD.tokens(provider, model, input_tokens=input_tokens, cached_tokens=cached, output_tokens=output,
                       reported_cost=reported)


def main():
    out = {'version': CARD.version, 'tokens': [], 'audio': [], 'characters': [], 'phone': [], 'billed_minutes': [],
           'rfc3339': [], 'round': [], 'events': [], 'invalid': []}
    for provider, model, i, c, o, reported in TOKENS:
        out['tokens'].append({'args': [provider, model, i, c, o, reported],
                              'price': price_json(CARD.tokens(provider, model, input_tokens=i, cached_tokens=c,
                                                              output_tokens=o, reported_cost=reported))})
    for args in AUDIO:
        out['audio'].append({'args': list(args), 'price': price_json(CARD.audio_seconds(*args))})
    for args in CHARACTERS:
        out['characters'].append({'args': list(args), 'price': price_json(CARD.characters(*args))})
    for args in PHONE:
        out['phone'].append({'args': list(args), 'price': price_json(CARD.telephony(*args))})
        out['billed_minutes'].append({'args': [args[0], args[2]], 'minutes': CARD.billed_minutes(args[0], args[2])})
    out['rfc3339'] = [{'epoch': t, 'text': events._rfc3339(t)} for t in INSTANTS]
    out['round'] = [{'value': v, 'digits': d, 'rounded': round(v, d)} for v, d in ROUNDS]
    for index, spec in enumerate(EVENTS):
        spec = dict(spec)
        price_spec = spec.pop('price')
        event = events.usage_event(**spec, price=priced(price_spec), event_id=f'case-{index}')
        out['events'].append({'inputs': {**spec, 'price': list(price_spec)}, 'event_id': f'case-{index}',
                              'event': event})
    for label, spec in INVALID:
        spec = dict(spec)
        price_spec = spec.pop('price')
        try:
            events.usage_event(**spec, price=priced(price_spec), event_id='invalid')
            raise SystemExit(f'the Python reference accepted the invalid case {label!r}')
        except events.MeteringEventError:
            pass
        out['invalid'].append({'label': label, 'inputs': {**spec, 'price': list(price_spec)}})
    out['sources'] = {str(p.relative_to(ROOT.parent)): hashlib.sha256(p.read_bytes()).hexdigest()
                      for p in [REF / 'vogon/gateway/metering/rate_card.py', REF / 'vogon/gateway/metering/events.py',
                                REF / 'vogon/gateway/metering/rate_cards.yaml']}
    target = ROOT / 'crates/metering/tests/python_cases.json'
    target.write_text(json.dumps(out, indent=2) + '\n')
    print(f'wrote {target.relative_to(ROOT)}: {sum(len(v) for v in out.values() if isinstance(v, list))} cases')


if __name__ == '__main__':
    main()
