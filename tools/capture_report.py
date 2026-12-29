#!/usr/bin/env python3
"""Build a provenance-preserving JSON report from an offline capture directory."""
import argparse
import hashlib
import json
from pathlib import Path

DIDS = {'f190': 'vin', 'f187': 'part_number', 'f189': 'software_version',
        'f191': 'hardware_number', 'f19e': 'asam_id', 'f1a2': 'asam_version',
        'f197': 'system_name', 'f1a3': 'hardware_revision', 'f1ad': 'engine_code'}
STATUS = ('test_failed', 'test_failed_this_cycle', 'pending', 'confirmed',
          'test_not_completed_since_clear', 'test_failed_since_clear',
          'test_not_completed_this_cycle', 'warning_indicator_requested')


def decode(request, response):
    """Decode only protocol envelopes; leave vendor records opaque."""
    if not request or not response:
        raise ValueError('empty request/response')
    if response[0] == 0x7f:
        if len(response) != 3 or response[1] != request[0]:
            raise ValueError('malformed negative response')
        return {'outcome': 'pending' if response[2] == 0x78 else 'negative_response',
                'nrc': f'{response[2]:02x}'}
    if response[0] != request[0] + 0x40:
        raise ValueError('response service mismatch')
    if request[0] == 0x22:
        if len(request) != 3 or len(response) < 3 or response[1:3] != request[1:3]:
            raise ValueError('DID mismatch')
        did, value = request[1:].hex(), response[3:]
        result = {'outcome': 'value', 'did': did, 'raw_value': value.hex(),
                  'field': DIDS.get(did), 'decoding': 'raw'}
        clean = value.rstrip(b'\0 ')
        if did in DIDS and clean and all(32 <= b <= 126 for b in clean):
            result.update(text=clean.decode('ascii'), decoding='ascii_identifier')
        return result
    if request[:2] == b'\x19\x02':
        if len(request) != 3 or response[:2] != b'\x59\x02' or len(response) < 3 or (len(response)-3) % 4:
            raise ValueError('malformed DTC list')
        records = []
        for i in range(3, len(response), 4):
            status = response[i+3]
            records.append({'raw_dtc': response[i:i+3].hex(), 'status': f'{status:02x}',
                            'status_flags': [name for bit, name in enumerate(STATUS) if status & (1 << bit)],
                            'has_failure_or_history_flag': bool(status & response[2] & 0xaf),
                            'oem_mapping': 'unresolved'})
        return {'outcome': 'dtc_list', 'requested_mask': f'{request[2]:02x}',
                'status_availability': f'{response[2]:02x}', 'records': records}
    if request[:2] in (b'\x19\x04', b'\x19\x06'):
        if len(request) != 6 or len(response) < 6 or response[1:5] != request[1:5]:
            raise ValueError('malformed DTC details')
        return {'outcome': 'dtc_detail', 'raw_dtc': request[2:5].hex(),
                'requested_record': f'{request[5]:02x}', 'status': f'{response[5]:02x}',
                'raw_records': response[6:].hex(), 'schema': 'unresolved'}
    return {'outcome': 'opaque', 'schema': 'unresolved'}


def build_report(root):
    root = Path(root)
    manifest = json.loads((root / 'manifest.json').read_text())
    runs = {run['name']: run for run in manifest}
    if len(runs) != len(manifest):
        raise ValueError('duplicate capture name')
    modules, run_modules = {}, {}
    for run in manifest:
        args = run['args']
        if '--tx-id' not in args or '--rx-id' not in args:
            continue  # Adapter recovery is not a vehicle module.
        tx = int(args[args.index('--tx-id') + 1], 16)
        rx = int(args[args.index('--rx-id') + 1], 16)
        key = f'{tx:03x}/{rx:03x}'
        module = modules.setdefault(key, {'tx_id': f'{tx:03x}', 'rx_id': f'{rx:03x}',
            'name_hint': run['name'].split('-identity')[0].split('-dtc')[0],
            'name_source': 'capture_operator', 'observations': [], 'incomplete_requests': [], 'runs': []})
        module['runs'].append(run)
        run_modules[run['name']] = module
    exchange_path = root / 'uds-exchanges.txt'
    for number, line in enumerate(exchange_path.read_text().splitlines(), 1):
        if not line or line.startswith('#'):
            continue
        case, req, resp = line.split('|')
        observation = decode(bytes.fromhex(req), bytes.fromhex(resp))
        observation.update(request=req, response=resp, source={
            'case': case, 'run_started_utc': runs[case]['started_utc'],
            'file': exchange_path.name, 'line': number, 'trace': case + '.trace.txt'})
        run_modules[case]['observations'].append(observation)
    for incomplete in json.loads((root / 'incomplete-exchanges.json').read_text()):
        run_modules[incomplete['case']]['incomplete_requests'].append(incomplete)
    for module in modules.values():
        observations = module['observations']
        module['response_state'] = ('responded' if any(o['outcome'] != 'pending' for o in observations)
                                    else 'no_complete_reply')
        module['has_incomplete_requests'] = bool(module['incomplete_requests'])
        module['dtc_read_state'] = ('read' if any(o['outcome'] == 'dtc_list' for o in observations)
                                   else 'not_observed')
    return {'schema_version': 1, 'source_kind': 'offline_vehicle_capture',
            'source_files': {name: hashlib.sha256((root/name).read_bytes()).hexdigest()
                             for name in ('manifest.json', 'uds-exchanges.txt', 'incomplete-exchanges.json')},
            'limitations': ['Module names are operator hints, not gateway discovery.',
                            'No complete reply does not prove module absence.',
                            'Observation times are run start times, not individual frame timestamps.',
                            'OEM DTC descriptions and record schemas remain unresolved.'],
            'modules': list(modules.values()),
            'adapter_runs': [r for r in manifest if r['name'] not in run_modules]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('capture', type=Path)
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    output = json.dumps(build_report(args.capture), ensure_ascii=False, indent=2) + '\n'
    if args.output:
        args.output.write_text(output)
    else:
        print(output, end='')


if __name__ == '__main__':
    main()
