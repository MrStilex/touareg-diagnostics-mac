from pathlib import Path
import sqlite3
import tempfile
import unittest
from export_sensor_catalog import export


class ExportTests(unittest.TestCase):
    def test_links_same_source_only_and_never_infers_decoder(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / 'catalog.sqlite'
            with sqlite3.connect(path) as db:
                db.executescript('''
                    CREATE TABLE files(source_id TEXT,relative_path TEXT,sha256 TEXT);
                    CREATE TABLE decoded_rod_sections(source_sha256 TEXT,stem TEXT,tag TEXT,decoded_rows BLOB);
                ''')
                for source, suffix in [('wanted', 'a'), ('other', 'b')]:
                    for stem, tag, rows in [('EV_Test', 'MWB', '000002,0D\r\n'),
                                           ('RM', 'MWB', '000001,1\r\n000002,62469,,4,5\r\n'),
                                           ('TTText-RUS', 'TXT', '000002,Температура, двигателя,2,123\r\n')]:
                        sha = stem + suffix
                        if source == 'other' and stem == 'RM':
                            rows = '000001,1\r\n000002,65535\r\n'
                        db.execute('INSERT INTO files VALUES (?,?,?)', (source, stem+'.rod', sha))
                        db.execute('INSERT INTO decoded_rod_sections VALUES (?,?,?,?)',
                                   (sha, stem, tag, rows.encode('cp1251')))
            result = export(path, 'wanted', 'EV_Test', '001')
            sensor = result['sensors'][0]
            self.assertEqual(sensor['query']['did'], 62469)
            self.assertEqual(sensor['label'], 'Температура, двигателя')
            self.assertEqual(sensor['parameter'], 'температура-двигателя')
            self.assertIsNone(sensor['decoder'])
            self.assertFalse(sensor['decoder_verified'])
            self.assertEqual(sensor['provenance']['rm_sha256'], 'RMa')
            self.assertEqual(result, export(path, 'wanted', 'EV_Test', '001'))
            self.assertNotEqual(result['revision'], export(path, 'wanted', 'EV_Test', '002')['revision'])
            with self.assertRaises(ValueError):
                export(path, 'missing', 'EV_Test', '001')
            with sqlite3.connect(path) as db:
                db.execute("UPDATE decoded_rod_sections SET decoded_rows=? WHERE source_sha256='EV_Testa'", (b'000003,0D',))
            with self.assertRaises(ValueError):
                export(path, 'wanted', 'EV_Test', '001')


if __name__ == '__main__':
    unittest.main()
