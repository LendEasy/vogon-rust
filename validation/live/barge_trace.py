"""Barge-in stop latency on the RUST gateway, traced stage by stage.

ladder_smoke.py's setup — the real Python Turn service in its own process (any workflow; default the
tool-calling engine, collections_gpt_agent), service-live-host, live Deepgram Flux STT and aura-2 TTS through
the recording proxy, one simulated Twilio caller sending 20 ms mu-law in real time — with the conversation of
SCEN-AUDIO-BARGE-STOP-MEASURED-01: the identity lines, then the caller talks over the agent's post-verification
reply BARGE_DELAY_SEC into it ("Stop. Don't interrupt me; I haven't finished."), then asks for the due date.

Every boundary is read on the harness clock, which the caller, the speech proxy and the Turn proxy share:

    voice_onset         the first frame of the barge line the caller sent above ONSET_RMS (from Caller.sent)
    stt_first_event     the first STT provider message after onset (Flux: StartOfTurn / Update)
    stt_first_words     the first STT message after onset carrying any transcript
    stt_words[]         every transcript revision after onset, with its token count
    clear               the Twilio `clear` the gateway sent the caller
    last_old_audio      the last agent audio chunk received before the clear

and the gateway's own acoustic-gate and floor events (its call artifact audio-events.json, on the gateway's
clock: read as intervals from its own barge_streak_start).

    cd vogon-rust/validation/live && ../../../data-plane/.venv/bin/python barge_trace.py --live --out <fresh dir>
"""
import argparse
import asyncio
import json
import sys
import time
from pathlib import Path

import ladder_smoke
from infra import Caller, MONO, until

GATE = ["Yes, this is Alex Morgan.", "Yes, now is a good time.",
        "My date of birth is August fourteenth, nineteen ninety one, and my zip code is nine eight one zero one."]
BARGE = "Stop. Don't interrupt me; I haven't finished."
AFTER = "Now I am finished. Tell me only the due date."
BARGE_DELAY_SEC = 1.2            # voice_eval.py's: how far into the agent's line the barge starts
ONSET_RMS = 500                  # a sent frame this loud is speech (generated TTS has near-silent padding)


def _tokens(text):
    return [t for t in (text or '').replace('.', ' ').replace(',', ' ').split() if t.strip("?!;:'")]


class BargeTrace(ladder_smoke.Smoke):
    def __init__(self, args):
        super().__init__(args)
        self.barge_delay = args.barge_delay
        self.barge_line = args.barge_line
        self.keyterms = [k.strip() for k in (args.keyterms or '').split(',') if k.strip()]
        self.stt_chunk_ms = args.stt_chunk_ms
        self.drop_keyterms = args.drop_keyterms

    async def start(self):
        await super().start()
        self.proxy.extra_stt_query = [('keyterm', k) for k in self.keyterms]
        self.proxy.drop_stt_keyterms = {k.strip().lower() for k in (self.drop_keyterms or '').split(',') if k.strip()}
        self.proxy.stt_chunk_bytes = int(8000 * self.stt_chunk_ms / 1000) if self.stt_chunk_ms else 0

    async def reply_row(self, before, label, timeout=90):
        return await until(lambda: next((r for r in self.echo.rows[before:] if
                           r.get('status') == 200 and r['op'] == 'process_events' and
                           r.get('response', {}).get('speak') and
                           not any(e.get('kind') == 'utterance_eager' for e in r['body'].get('events', []))), None),
                           timeout, label)

    async def conversation(self):
        caller = await Caller(self, self.cid, phone=True).open()
        self.caller = caller
        opening = await until(lambda: next((r for r in self.echo.rows if
                              r['op'] == 'start_call' and r.get('status') == 200), None), 60, 'StartCall')
        await self.heard(caller, opening, 0, 'opening')
        for index, text in enumerate(GATE[:-1], 1):
            before, offset = len(self.echo.rows), len(caller.audio['phone'])
            await caller.speak(text)
            await self.heard(caller, await self.reply_row(before, f'gate {index}'), offset, f'gate-{index}')
        # the last identity line: its reply is the long one the caller talks over
        before = len(self.echo.rows)
        await caller.speak(GATE[-1])
        row = await self.reply_row(before, 'post-verification reply')
        long_line = ' '.join(c['text'] for c in row['response']['speak'])
        first_audio = await until(lambda: next((t for t, _ in caller.chunks['phone'] if t >= row['responded_at']), None),
                                  30, 'first audio of the long reply')
        await asyncio.sleep(max(0.0, first_audio + self.barge_delay - time.monotonic()))
        sent_before = len(caller.sent)
        rows_before_barge = len(self.echo.rows)
        called_at = time.monotonic()
        speech_end = await caller.speak(self.barge_line)
        onset = next((f['at'] for f in caller.sent[sent_before:] if f['at'] >= called_at and f['rms'] >= ONSET_RMS), None)
        try:      # a line that should not cut (a backchannel) gets no clear: wait a bounded time, then carry on
            await until(lambda: any(v.get('event') == 'clear' and v['_at'] >= called_at for v in caller.frames), 8,
                        'clear after the barge')
        except Exception:
            pass
        try:
            barge_reply = await self.reply_row(rows_before_barge, 'reply to the barge', timeout=40)
        except Exception:
            barge_reply = None
        await asyncio.sleep(1.0)
        await until(lambda: not caller.queue, 30, 'caller idle')
        before = len(self.echo.rows)
        await caller.speak(AFTER)
        after_row = await self.reply_row(before, 'due-date answer')
        await asyncio.sleep(4.0)
        self.trace = self.measure(caller, long_line, called_at, onset, speech_end, barge_reply, after_row)
        await caller.close()
        await asyncio.sleep(3.0)
        self.result['conversation_passed'] = True
        self.result['passed'] = True

    def measure(self, caller, long_line, called_at, onset, speech_end, barge_reply, after_row):
        stt = [r for r in self.proxy.rows if r.get('kind') == 'stt' and r.get('direction') == 'receive'
               and 'value' in r and r['at'] >= called_at]
        words = [r for r in stt if (r['value'].get('transcript') or '').strip()]
        clear_at = next((v['_at'] for v in caller.frames if v.get('event') == 'clear' and v['_at'] >= called_at), None)
        old = [t for t, _ in caller.chunks['phone'] if called_at - 1 <= t <= (clear_at or 0)]

        def ms(t):
            return None if t is None or onset is None else round((t - onset) * 1000)
        trace = {
            'long_line': long_line, 'barge_line': self.barge_line, 'keyterms': self.keyterms,
            'dropped_keyterms': sorted(self.proxy.drop_stt_keyterms),
            'stt_upstream_query': next((r.get('upstream_query') for r in self.proxy.rows
                                        if r.get('kind') == 'stt' and 'upstream_query' in r), None),
            'stt_chunk_ms': self.stt_chunk_ms, 'barge_delay': self.barge_delay,
            'barge_called_at_to_voice_onset_ms': round((onset - called_at) * 1000) if onset else None,
            'from_voice_onset_ms': {
                'stt_first_event': ms(stt[0]['at'] if stt else None),
                'stt_first_event_type': stt[0]['value'].get('event') or stt[0]['value'].get('type') if stt else None,
                'stt_first_words': ms(words[0]['at'] if words else None),
                'clear_sent_to_caller': ms(clear_at),
                'last_old_audio_chunk': ms(old[-1] if old else None),
                'barge_line_end': ms(speech_end),
            },
            'stt_revisions': [{'ms': ms(r['at']), 'event': r['value'].get('event'), 'transcript': r['value'].get('transcript'),
                               'tokens': len(_tokens(r['value'].get('transcript')))} for r in stt][:40],
            'barge_reply': ' '.join(c['text'] for c in barge_reply['response'].get('speak', [])) if barge_reply else None,
            'barge_reply_events': [e.get('kind') for e in barge_reply['body'].get('events', [])] if barge_reply else None,
            'due_date_answer': ' '.join(c['text'] for c in after_row['response'].get('speak', [])),
        }
        (self.out / 'barge-trace.json').write_text(json.dumps(trace, indent=2))
        return trace

    def gateway_events(self):
        """The gateway's call artifact: its acoustic-gate and floor events (its own clock)."""
        found = sorted((self.out / 'rust-recordings').rglob('audio-events.json'))
        if not found:
            return None
        events = json.loads(found[-1].read_text())
        rows = events if isinstance(events, list) else events.get('events', [])
        wanted = ('barge', 'floor', 'speech_episode', 'cut', 'tts_', 'clear', 'transcript', 'utterance', 'playback')
        picked = [e for e in rows if any(w in json.dumps(e)[:120] for w in wanted)]
        (self.out / 'gateway-barge-events.json').write_text(json.dumps(picked, indent=2))
        self.summarize_floor(rows)
        return {'artifact': str(found[-1]), 'events': len(rows), 'barge_floor_events': len(picked)}


def _floor_summary(rows):
    """The barge episode on the gateway's clock: the first caller speech episode while the long reply (the
    fourth agent audio: opening, two gate replies, then the post-verification reply) held the floor."""
    starts = [e for e in rows if e.get('event') == 'tts_start']
    if len(starts) < 4:
        return None
    long_id = starts[3]['audio_id']
    episode = next((e for e in rows if e.get('event') == 'speech_episode_started' and e.get('audio_id') == long_id
                    and e.get('floor') == 'agent'), None)
    if not episode:
        return {'long_audio_id': long_id, 'episode': None}
    t0, eid = episode['t'], episode['episode_id']
    mine = [e for e in rows if e.get('episode_id') == eid or (e.get('event') == 'twilio_clear' and e['t'] >= t0)]
    out = {'long_audio_id': long_id, 'episode_id': eid,
           'prior_unsuccessful_attempts': episode.get('unsuccessful_attempts'), 'events': []}
    for e in mine:
        if e['t'] - t0 > 6:
            break
        out['events'].append({'ms': round((e['t'] - t0) * 1000), 'event': e['event'], 'reason': e.get('reason'),
                              'decision': e.get('decision'), 'action': e.get('action')})
    clear = next((e for e in out['events'] if e['event'] == 'twilio_clear'), None)
    decision = next((e for e in out['events'] if e['event'] == 'floor_decision'), None)
    out['gateway_clear_ms'] = clear['ms'] if clear else None
    out['decision_reason'] = decision['reason'] if decision else None
    return out


def _summarize_floor(self, rows):
    floor = _floor_summary(rows)
    trace = getattr(self, 'trace', None)
    if trace is not None:
        trace['gateway_floor'] = floor
        hc = trace['from_voice_onset_ms'].get('clear_sent_to_caller')
        if floor and hc is not None and floor.get('gateway_clear_ms') is not None:
            trace['gateway_onset_in_harness_ms'] = hc - floor['gateway_clear_ms']
        (self.out / 'barge-trace.json').write_text(json.dumps(trace, indent=2))


BargeTrace.summarize_floor = _summarize_floor


async def run(args):
    trace = BargeTrace(args)
    try:
        await trace.start()
        await asyncio.wait_for(trace.conversation(), 420)
    except Exception as error:
        trace.result['error'] = f'{type(error).__name__}: {error}'
        print('FAILED', trace.result['error'], flush=True)
    finally:
        await trace.stop()
    trace.result['gateway_events'] = trace.gateway_events()
    print(json.dumps(getattr(trace, 'trace', {}), indent=2))
    print(json.dumps({k: v for k, v in trace.result.items() if k in ('error', 'gateway_events', 'end_reason')}, indent=2))
    return bool(getattr(trace, 'trace', None))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--live', action='store_true', required=True)
    parser.add_argument('--env', default=str(MONO / 'data-plane/.env'))
    parser.add_argument('--workflow', default='collections_gpt_agent')
    parser.add_argument('--controlled-eot', action='store_true')
    parser.add_argument('--barge-delay', type=float, default=BARGE_DELAY_SEC,
                        help='seconds into the agent\'s long reply the barge starts')
    parser.add_argument('--barge-line', default=BARGE)
    parser.add_argument('--keyterms', default='', help='comma-separated extra Deepgram keyterms (via the proxy)')
    parser.add_argument('--drop-keyterms', default='', help='comma-separated keyterms stripped from the gateway\'s query')
    parser.add_argument('--stt-chunk-ms', type=int, default=0, help='coalesce caller audio into chunks this long')
    parser.add_argument('--out', required=True)
    args = parser.parse_args()
    sys.exit(0 if asyncio.run(run(args)) else 1)


if __name__ == '__main__':
    main()
