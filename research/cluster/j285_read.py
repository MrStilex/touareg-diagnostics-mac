"""Look up dashboard label references in a local VW526 project archive."""
import argparse
import gzip
import re
import struct
import zipfile
import zlib


def strings(project):
    names = {}
    for prefix, codec, width in [('A', 'ascii', 1), ('U', 'utf-16le', 2)]:
        data = gzip.decompress(project.read(prefix + 'StringData.data.gz'))
        index = gzip.decompress(project.read(prefix + 'StringData.idx.gz'))
        for offset, key in struct.iter_unpack('<II', index[4:]):
            length, = struct.unpack_from('<I', data, offset)
            value = data[offset + 4:offset + 4 + length * width]
            names.setdefault(key, []).append(value.decode(codec, errors='replace'))
    return names


def streams(data):
    offset = 0
    while data:
        stream = zlib.decompressobj()
        block = stream.decompress(data)
        if not stream.eof:
            raise ValueError(f'Truncated stream at {offset}')
        yield offset, block
        offset += len(data) - len(stream.unused_data)
        data = stream.unused_data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('project', help='path to your VW526 ZIP')
    parser.add_argument('pattern', help='case-insensitive regular expression')
    args = parser.parse_args()
    pattern = re.compile(args.pattern, re.I)
    with zipfile.ZipFile(args.project) as project:
        names = strings(project)
        board = project.read('0.0.0@BV_DashBoardUDS.bv.db')
    for offset, block in streams(board):
        for i in range(len(block) - 3):
            key, = struct.unpack_from('<I', block, i)
            for name in names.get(key, ()):
                if pattern.search(name):
                    print(offset, i, name)


if __name__ == '__main__':
    main()
