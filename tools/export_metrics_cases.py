"""Record the Python metrics reference's answers for the Rust metrics crate to replay.

Development-time tool only; Rust never loads Python. Runs the Python gateway's OTLP encoder
(voice-gateway/vogon/gateway/metrics/otel.py) over fixed rows and writes
crates/metrics/tests/python_cases.json, with the source hash it was generated from. Re-run after
any change to the Python metrics files:

    python3 tools/export_metrics_cases.py
"""
import hashlib
import importlib
import json
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
REF = ROOT.parent / 'voice-gateway'
sys.path.insert(0, str(REF))
otel = importlib.import_module('vogon.gateway.metrics.otel')

PID = 4242
# (ts_ms, legacy metric, workflow label, value, tags): what the gateway emits, plus every instrument kind
ROWS = [
    (1764590000123, 'response_latency_ms', 'acme/collections', 1840.0, {'agent_id': 'maya', 'instance_id': 'call-7'}),
    (1764590000456, 'tts_first_chunk_ms', 'acme/collections', 92.53, {'instance_id': 'call-7'}),
    (1764590001789, 'front_first_chunk_ms', 'acme/collections', 310.0, {'instance_id': 'call-7'}),
    (1764590002000, 'response_latency_ms', 'acme/collections', 12000.5, {'agent_id': 'unknown', 'instance_id': 'call-7'}),
    (1764590003000, 'llm_input_tokens', 'acme', 1400.0, {'instance_id': 'call-8', 'call_type': 'barge_judge'}),
    (1764590004000, 'call_completed', 'acme', 1.0, {'instance_id': 'call-8', 'end_reason': 'hangup'}),
    (1764590005000, 'a_metric_not_in_the_table', 'acme', 7.0, {'instance_id': 'call-8'}),
]
HOURS = [0, 1764590000123, 1764590399999, 1764590400000, 951782400250, 4102444799999]


def main():
    request = otel.encode_request(ROWS, service='voice-gateway')
    for attribute in request['resourceMetrics'][0]['resource']['attributes']:
        if attribute['key'] == 'process.pid':
            attribute['value'] = {'intValue': str(PID)}
    source = REF / 'vogon/gateway/metrics/otel.py'
    out = {
        'source_sha256': hashlib.sha256(source.read_bytes()).hexdigest(),
        'namespace': otel.settings.metrics_namespace,
        'pid': PID,
        'rows': [{'ts_ms': ts, 'metric': m, 'workflow_id': w, 'value': v, 'tags': t} for ts, m, w, v, t in ROWS],
        'request': request,
        'hours': [{'ts_ms': ts, 'hour': datetime.fromtimestamp(ts / 1000.0, tz=timezone.utc).strftime('%Y-%m-%d-%H')}
                  for ts in HOURS],
    }
    target = ROOT / 'crates/metrics/tests/python_cases.json'
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(json.dumps(out, indent=1) + '\n')
    print(f'wrote {target}')


if __name__ == '__main__':
    main()
