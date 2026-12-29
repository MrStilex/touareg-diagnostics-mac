#!/usr/bin/env python3
"""Compare recorded DTCs with decoded ROD candidates; never assert exact variant selection."""
import argparse
import json
from pathlib import Path
import sqlite3
from capture_report import build_report


def text_lines(value):
    return (value.decode('ascii') if isinstance(value, bytes) else value).splitlines()


def match_report(capture, catalog, source='vcds24'):
    report = build_report(capture)
    with sqlite3.connect(Path(catalog).resolve().as_uri() + '?mode=ro', uri=True) as db:
        db.execute('PRAGMA query_only=ON')
        db.execute('BEGIN')  # Consistent snapshot while the decoder agent continues importing.
        files = {}
        for path, sha in db.execute('SELECT relative_path,sha256 FROM files WHERE source_id=?', (source,)):
            if Path(path).suffix.lower() in ('.rod', '.odx'):
                files.setdefault(Path(path).stem.upper(), []).append((path, sha))
        globals_ = files.get('RD', [])
        if len(globals_) != 1:
            raise ValueError('source must contain exactly one RD catalog')
        rd_path, rd_sha = globals_[0]
        output = []
        for module in report['modules']:
            identifiers = {}
            for obs in module['observations']:
                if obs.get('field') in ('asam_id', 'asam_version', 'part_number') and obs.get('text'):
                    identifiers.setdefault(obs['field'], set()).add(obs['text'])
            asams = identifiers.get('asam_id', set())
            records = {}
            for obs in module['observations']:
                if obs['outcome'] != 'dtc_list':
                    continue
                for record in obs['records']:
                    records.setdefault(record['raw_dtc'], []).append({
                        'status': record['status'], 'status_flags': record['status_flags'],
                        'source': obs['source'], 'request': obs['request']})
            if not records:
                continue
            queue = []
            if len(asams) == 1:
                asam = next(iter(asams)).upper()
                for stem, values in files.items():
                    base = stem.removeprefix('IV_')
                    if base == asam or base.startswith(asam + '_'):
                        queue.extend((path, sha, []) for path, sha in values)
            visited, candidates = set(), []
            matches = {code: [] for code in records}
            while queue:
                path, sha, parents = queue.pop(0)
                if (path, sha) in visited:
                    continue
                visited.add((path, sha))
                candidates.append({'path': path, 'sha256': sha, 'include_chain': parents})
                sections = db.execute('SELECT tag,source_offset,decoded_rows,status FROM decoded_rod_sections WHERE source_sha256=? AND upper(stem)=? AND tag IN (\'DTC\',\'INC\')', (sha, Path(path).stem.upper())).fetchall()
                for tag, offset, rows, status in sections:
                    for number, row in enumerate(text_lines(rows), 1):
                        fields = row.split(',')
                        if tag == 'INC':
                            if len(fields) > 1:
                                for child_path, child_sha in files.get(fields[1].upper(), []):
                                    queue.append((child_path, child_sha, parents + [path]))
                            continue
                        if not fields[0].isdigit():
                            continue
                        index = int(fields[0])
                        entry = db.execute('SELECT raw_dtc,text_key,oem_text,fields_json FROM dtc_catalog_entries WHERE source_sha256=? AND row_ordinal=?', (rd_sha, index)).fetchone()
                        if entry is None:
                            continue
                        raw, key, description, global_fields = entry
                        code = f'{raw:06x}'
                        if code not in matches:
                            continue
                        matches[code].append({'local_path': path, 'local_sha256': sha,
                            'section': 'DTC', 'section_offset': offset, 'line': number,
                            'local_row': row, 'decode_status': status, 'include_chain': parents,
                            'global_path': rd_path, 'global_sha256': rd_sha, 'global_row': index,
                            'global_fields': json.loads(global_fields), 'text_key': key,
                            'oem_text': description})
            dtcs = []
            for code, observations in records.items():
                links = matches[code]
                texts = sorted({link['oem_text'] for link in links if link['oem_text']})
                dtcs.append({'raw_dtc': code, 'observations': observations,
                    'binding': 'candidate_content_link_version_unresolved' if links else 'unresolved',
                    'candidate_texts': texts, 'text_conflict': len(texts) > 1, 'links': links})
            output.append({'tx_id': module['tx_id'], 'rx_id': module['rx_id'],
                'name_hint': module['name_hint'],
                'identifiers': {key: sorted(values) for key, values in identifiers.items()},
                'candidate_files': candidates, 'dtcs': dtcs})
    return {'schema_version': 1, 'catalog_source': source, 'capture_hashes': report['source_files'],
        'limitations': ['Filename/INC candidates are not confirmed ASAM-version selection.',
            'Only local DTC row -> same-source RD row links are used; no global raw-code-only lookup.',
            'Candidate texts do not replace original diagnostic data or status.',
            'No OEM environment fields or gateway bit-to-module mapping decoded.'], 'modules': output}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('capture', type=Path)
    parser.add_argument('--catalog', type=Path, required=True)
    parser.add_argument('--source', default='vcds24')
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    result = match_report(args.capture, args.catalog, args.source)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2) + '\n')
    for module in result['modules']:
        dtcs = module['dtcs']
        print(f"{module['name_hint']} {module['tx_id']}/{module['rx_id']}: "
              f"{sum(bool(d['links']) for d in dtcs)}/{len(dtcs)} candidates; "
              f"{sum(d['text_conflict'] for d in dtcs)} text conflicts")


if __name__ == '__main__':
    main()
