#!/usr/bin/env python3
"""Export direct MWB candidates from the research SQLite as a raw-only CLI catalog.

No native variant resolver or formula inference: includes are deliberately excluded.
The specified ASAM version restricts use, it is not evidence of variant resolution.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sqlite3


def export(database, source, asam, version):
    with sqlite3.connect(Path(database).resolve().as_uri() + '?mode=ro', uri=True) as db:
        db.execute('PRAGMA query_only=ON')
        db.execute('BEGIN')
        files = {}
        for path, sha in db.execute('SELECT relative_path,sha256 FROM files WHERE source_id=?', (source,)):
            files.setdefault(Path(path).stem.upper(), set()).add(sha)

        def section(stem, tag, encoding='ascii'):
            hashes = files.get(stem.upper(), set())
            if len(hashes) != 1:
                raise ValueError(f'{stem}: expected one same-source file, got {len(hashes)}')
            sha = next(iter(hashes))
            rows = db.execute('SELECT decoded_rows FROM decoded_rod_sections WHERE source_sha256=? AND upper(stem)=? AND tag=?', (sha, stem.upper(), tag)).fetchall()
            if len(rows) != 1 or rows[0][0] is None:
                raise ValueError(f'{stem}/{tag}: expected one decoded section')
            content = rows[0][0]
            return sha, (content.decode(encoding) if isinstance(content, bytes) else content).splitlines()

        local_sha, local = section(asam, 'MWB')
        rm_sha, rm = section('RM', 'MWB')
        text_sha, texts = section('TTText-RUS', 'TXT', 'cp1251')
        labels = {}
        for row in texts:
            fields = row.split(',', 1)
            if len(fields) == 2 and fields[0].isdigit():
                # Last two columns carry dictionary metadata; captions may contain commas.
                labels[int(fields[0])] = fields[1].rsplit(',', 2)[0]
        sensors, used = [], set()
        for line, row in enumerate(local, 1):
            index = int(row.split(',')[0])
            if not 1 <= index <= len(rm):
                raise ValueError(f'MWB row {line}: invalid RM reference {index}')
            fields = rm[index-1].split(',')
            if len(fields) < 2 or not fields[0].isdigit() or not fields[1].isdigit():
                raise ValueError(f'RM row {index}: unsupported layout')
            did = int(fields[1])
            if not 0 <= did <= 65535:
                raise ValueError(f'RM row {index}: invalid DID candidate')
            label = labels.get(int(fields[0]), f'Параметр MWB {index}')
            name = re.sub(r'[^\w]+', '-', label.lower()).strip('-') or f'mwb-{index}'
            if name in used:
                name += f'-mwb-{index}-{line}'
            used.add(name)
            sensors.append(dict(parameter=name, label=label, entry_id=f'{source}:{local_sha}:MWB:{line}',
                                query=dict(protocol='uds', did=did), decoder=None, decoder_verified=False,
                                provenance=dict(local_sha256=local_sha, rm_sha256=rm_sha, text_sha256=text_sha,
                                                local_line=line, local_row=row, rm_line=index, rm_row=rm[index-1],
                                                binding='candidate-variant-unresolved', includes_expanded=False)))
    catalog = dict(revision='', asam_id=asam, asam_version=version, sensors=sensors)
    catalog['revision'] = hashlib.sha256(json.dumps(catalog, ensure_ascii=False, sort_keys=True).encode()).hexdigest()
    return catalog


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--sqlite', type=Path, required=True)
    parser.add_argument('--source', default='vcds24')
    parser.add_argument('--asam', required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    catalog = export(args.sqlite, args.source, args.asam, args.version)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open('x', encoding='utf-8') as out:
        json.dump(catalog, out, ensure_ascii=False, indent=2)
        out.write('\n')
    print(f'{len(catalog["sensors"])} raw-only candidates -> {args.output}')


if __name__ == '__main__':
    main()
