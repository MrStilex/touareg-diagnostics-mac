#!/usr/bin/env python3
"""Index the member list and public text resources of a local VCDS installer."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import sqlite3
import subprocess
import tempfile


SCHEMA = """
CREATE TABLE source(installer TEXT, sha256 TEXT, schema_version INTEGER);
CREATE TABLE files(id INTEGER PRIMARY KEY, path TEXT, extension TEXT, size INTEGER,
                   modified TEXT, encoding TEXT);
CREATE INDEX files_path ON files(path COLLATE NOCASE);
CREATE TABLE models(file_id INTEGER, line INTEGER, chassis TEXT, model TEXT,
                    PRIMARY KEY(file_id,line));
CREATE TABLE addresses(file_id INTEGER, line INTEGER, position INTEGER, address TEXT,
                       PRIMARY KEY(file_id,line,position));
CREATE TABLE redirects(file_id INTEGER, line INTEGER, target TEXT, pattern TEXT,
                       extra_arguments TEXT, comment TEXT, PRIMARY KEY(file_id,line));
CREATE INDEX redirects_pattern ON redirects(pattern COLLATE NOCASE);
CREATE TABLE labels(file_id INTEGER, line INTEGER, kind TEXT, record_key TEXT,
                    field TEXT, title TEXT, description TEXT, parts_json TEXT, comment TEXT,
                    PRIMARY KEY(file_id,line));
CREATE INDEX labels_lookup ON labels(kind,record_key);
"""
APP_ID = 0x56434C49
GROUPS = {'': 'measurement', 'A': 'adaptation', 'B': 'basic_setting'}


def members(installer):
    listing = subprocess.check_output(
        ['7zz', 'l', '-slt', '-ba', '-sccUTF-8', '--', installer], text=True, encoding='utf-8')
    for block in listing.strip().split('\n\n'):
        values = dict(line.split(' = ', 1) for line in block.splitlines() if ' = ' in line)
        if 'Path' in values:
            yield values


def text_member(name):
    parts = name.split('/')
    return name.lower() == 'autoscan.txt' or (
        len(parts) >= 2 and parts[0].lower() == 'labels' and name.lower().endswith('.lbl'))


def decode(data, name):
    if data.startswith((b'\xff\xfe', b'\xfe\xff')):
        return data.decode('utf-16'), 'utf-16'
    for encoding in ['utf-8-sig', 'cp1251' if re.search(rb'[\xc0-\xff]{3,}', data)
                     and ('/rus/' in name.lower() or name.lower() == 'autoscan.txt') else 'cp1252',
                     'latin-1']:
        try:
            return data.decode(encoding), encoding
        except UnicodeDecodeError:
            continue


def index_lines(db, file_id, name, data):
    text, encoding = decode(data, name)
    db.execute('UPDATE files SET encoding=? WHERE id=?', (encoding, file_id))
    for line, raw in enumerate(text.split('\n'), 1):
        content, _, comment = raw.strip().partition(';')
        if not content.strip():
            continue
        parts = [part.strip() for part in content.split(',')]
        key = parts[0].upper()
        if name.lower() == 'autoscan.txt':
            if len(parts) < 3 or not all(re.fullmatch('[0-9A-Fa-f]{2}', a) for a in parts[2:]):
                raise ValueError(f'{name}:{line}: unexpected AutoScan row')
            db.execute('INSERT INTO models VALUES (?,?,?,?)', (file_id, line, key, parts[1]))
            db.executemany('INSERT INTO addresses VALUES (?,?,?,?)',
                           ((file_id, line, i, a.upper()) for i, a in enumerate(parts[2:], 1)))
            continue
        if key == 'REDIRECT' and len(parts) >= 3:
            db.execute('INSERT INTO redirects VALUES (?,?,?,?,?,?)',
                       (file_id, line, parts[1], parts[2], json.dumps(parts[3:], ensure_ascii=False),
                        comment.strip()))
            continue
        group = re.fullmatch(r'([AB]?)[0-9]+', key)
        field = None
        if group and len(parts) >= 2:
            kind, field, captions = GROUPS[group[1]], parts[1], parts[2:]
        elif key == 'LC' and len(parts) >= 3:
            kind, field, captions = 'long_coding', ','.join(parts[1:3]), parts[3:]
        elif re.fullmatch(r'C[0-9]+', key):
            kind, captions = 'coding', parts[1:]
        else:
            continue
        db.execute('INSERT INTO labels VALUES (?,?,?,?,?,?,?,?,?)',
                   (file_id, line, kind, key, field, next(iter(captions), ''), ','.join(captions[1:]),
                    json.dumps(parts, ensure_ascii=False), comment.strip()))


def build(installer, database, digest, scratch):
    selected, folded = {}, set()
    with sqlite3.connect(database) as db:
        db.executescript(SCHEMA)
        db.execute(f'PRAGMA application_id={APP_ID}')
        db.execute('INSERT INTO source VALUES (?,?,1)', (installer.name, digest))
        for entry in members(installer):
            name = entry['Path']
            file_id = db.execute('INSERT INTO files(path,extension,size,modified) VALUES (?,?,?,?)',
                                 (name, PurePosixPath(name).suffix.lower(), int(entry['Size']) if entry.get('Size') else None,
                                  entry.get('Modified') or None)).lastrowid
            if text_member(name):
                if (not all(re.fullmatch(r'[\w .+()-]+', p) and p not in ('.', '..')
                            for p in name.split('/')) or name.casefold() in folded or
                        any(entry.get(k) for k in ('Symbolic Link', 'Hard Link'))):
                    raise ValueError(f'Unsupported text member path: {name!r}')
                folded.add(name.casefold())
                selected[name] = file_id
        if 'autoscan.txt' not in folded:
            raise ValueError('AutoScan.txt missing')
        listing = scratch / 'members.txt'
        listing.write_text('\n'.join(selected) + '\n', encoding='utf-8')
        dest = scratch / 'texts'
        subprocess.run(['7zz', 'x', '-bd', '-bb0', '-spd', '-scsUTF-8', f'-o{dest}',
                        installer, f'@{listing}'], check=True, stdout=subprocess.DEVNULL)
        for name, file_id in selected.items():
            path = dest / name
            if not path.resolve().is_relative_to(dest) or not path.is_file() or path.is_symlink():
                raise ValueError(f'Unexpected extracted member: {name}')
            index_lines(db, file_id, name, path.read_bytes())


def index(installer, output):
    installer = installer.resolve(strict=True)
    with installer.open('rb') as f:
        digest = hashlib.sha256()
        for block in iter(lambda: f.read(1024 * 1024), b''):
            digest.update(block)
    sha = digest.hexdigest()
    if os.path.lexists(output):
        with sqlite3.connect(output.absolute().as_uri() + '?mode=ro', uri=True) as db:
            if (db.execute('PRAGMA application_id').fetchone() == (APP_ID,) and
                    db.execute('SELECT sha256,schema_version FROM source').fetchall() == [(sha, 1)]):
                return
        raise ValueError(f'Output already exists: {output}')
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        scratch = Path(temp).resolve()
        database = scratch / 'index.sqlite'
        build(installer, database, sha, scratch)
        os.link(database, output)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('installer', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    try:
        index(args.installer, args.output)
    except (OSError, sqlite3.Error, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'{error}\n')
