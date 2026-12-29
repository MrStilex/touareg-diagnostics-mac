import unittest
from capture_report import decode


class CaptureReportTests(unittest.TestCase):
    def test_pending_and_negative_are_not_empty_success(self):
        self.assertEqual(decode(bytes.fromhex('22f19e'), bytes.fromhex('7f2278'))['outcome'], 'pending')
        self.assertEqual(decode(bytes.fromhex('222a2d'), bytes.fromhex('7f2231'))['outcome'], 'negative_response')
        with self.assertRaises(ValueError):
            decode(bytes.fromhex('22f19e'), bytes.fromhex('7f1978'))

    def test_malformed_or_mismatched_data_rejected(self):
        for request, response in [('22f187', '62f18930'), ('1902ff', '5902ff0016'),
                                  ('1906001661ff', '590600300308'), ('22f187', '')]:
            with self.subTest(request=request, response=response), self.assertRaises(ValueError):
                decode(bytes.fromhex(request), bytes.fromhex(response))

    def test_unknown_records_and_binary_dids_remain_opaque(self):
        result = decode(bytes.fromhex('222a26'), bytes.fromhex('622a26fda1e840fee0600d00'))
        self.assertEqual(result['raw_value'], 'fda1e840fee0600d00')
        self.assertNotIn('text', result)
        result = decode(bytes.fromhex('1906001661ff'), bytes.fromhex('59060016610901020170ffff'))
        self.assertEqual(result['raw_records'], '01020170ffff')
        self.assertEqual(result['schema'], 'unresolved')


if __name__ == '__main__':
    unittest.main()
