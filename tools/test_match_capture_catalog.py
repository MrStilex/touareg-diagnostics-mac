import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch
from match_capture_catalog import match_report


class CatalogMatchTests(unittest.TestCase):
    def test_same_source_row_reference_not_raw_code_and_conflicts_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            catalog = Path(directory) / 'catalog.sqlite'
            with sqlite3.connect(catalog) as db:
                db.executescript('''
                    CREATE TABLE files(source_id,relative_path,sha256);
                    CREATE TABLE decoded_rod_sections(source_sha256,stem,tag,source_offset,decoded_rows,status);
                    CREATE TABLE dtc_catalog_entries(source_sha256,row_ordinal,raw_dtc,text_key,oem_text,fields_json);
                ''')
                db.executemany('INSERT INTO files VALUES (?,?,?)', [
                    ('test', 'RD.rod', 'rd'), ('other', 'RD.rod', 'wrong-rd'),
                    ('test', 'EV_Test.rod', 'local'), ('test', 'IV_EV_Test_A.rod', 'variant')])
                db.executemany('INSERT INTO decoded_rod_sections VALUES (?,?,?,?,?,?)', [
                    ('local', 'EV_Test', 'DTC', 10, b'000002,AA\n', 'decoded'),
                    ('variant', 'IV_EV_Test_A', 'DTC', 20, b'000004,BB\n', 'decoded'),
                    ('local', 'EV_Test', 'INC', 30, b'000001,IV_EV_Test_A\n', 'decoded'),
                    ('variant', 'IV_EV_Test_A', 'INC', 40, b'000001,EV_Test\n', 'decoded')])
                db.executemany('INSERT INTO dtc_catalog_entries VALUES (?,?,?,?,?,?)', [
                    ('rd', 2, 0x1661, 100, 'candidate A', '[]'),
                    ('rd', 4, 0x1661, 101, 'candidate B', '[]'),
                    ('rd', 3, 0x3003, 102, 'global-only must not match', '[]'),
                    ('wrong-rd', 2, 0x1661, 103, 'wrong release', '[]')])
            report = {'source_files': {}, 'modules': [{
                'tx_id': '710', 'rx_id': '77a', 'name_hint': 'gateway', 'observations': [
                    {'field': 'asam_id', 'text': 'EV_Test', 'outcome': 'value'},
                    {'field': 'asam_version', 'text': '001', 'outcome': 'value'},
                    {'outcome': 'dtc_list', 'source': {'line': 1}, 'request': '1902ff', 'records': [
                        {'raw_dtc': '001661', 'status': '09', 'status_flags': ['test_failed']},
                        {'raw_dtc': '003003', 'status': '08', 'status_flags': ['confirmed']}]}]}]}
            with patch('match_capture_catalog.build_report', return_value=report):
                result = match_report('unused', catalog, 'test')
                module = result['modules'][0]
                self.assertEqual(len(module['candidate_files']), 2)  # Include cycle terminates.
                matched, unresolved = module['dtcs']
                self.assertEqual(matched['candidate_texts'], ['candidate A', 'candidate B'])
                self.assertTrue(matched['text_conflict'])
                self.assertEqual(matched['observations'][0]['status'], '09')
                self.assertIn('version_unresolved', matched['binding'])
                self.assertEqual(unresolved['links'], [])
                self.assertEqual(unresolved['binding'], 'unresolved')
                report['modules'][0]['observations'].append(
                    {'field': 'asam_id', 'text': 'EV_Other', 'outcome': 'value'})
                conflicting = match_report('unused', catalog, 'test')
                self.assertEqual(conflicting['modules'][0]['candidate_files'], [])


if __name__ == '__main__':
    unittest.main()
