"""Unit tests for check_overlay_policy's DATA_SOURCE rule (BACKLOG F-15).

The overlay renders themselves need kubectl; the rule is pure and tested here.
"""
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from check_overlay_policy import data_source_failures  # noqa: E402


def overlays(**labels):
    return {o: ({} if ds is None else {"DATA_SOURCE": ds}) for o, ds in labels.items()}


class DataSourceRule(unittest.TestCase):
    def test_todays_overlays_pass(self):
        self.assertEqual(
            data_source_failures(overlays(
                local="replay", ci="golden_replay", devbox="live_paper",
                livebox="none", prod="live")),
            [])

    def test_a_second_live_paper_environment_is_refused(self):
        failures = data_source_failures(overlays(
            local="live_paper", devbox="live_paper", prod="live"))
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("DATA_SOURCE=live_paper in devbox, local", failures[0])

    def test_a_missing_or_unknown_label_is_refused(self):
        failures = data_source_failures(overlays(local=None, ci="sip", devbox="live_paper"))
        self.assertEqual(len(failures), 2, failures)
        self.assertTrue(any(f.startswith("local: DATA_SOURCE=None") for f in failures))
        self.assertTrue(any(f.startswith("ci: DATA_SOURCE='sip'") for f in failures))

    def test_none_with_crypto_venues_is_refused_and_replay_may_keep_them(self):
        configs = overlays(local="replay", livebox="none")
        configs["local"]["CRYPTO_VENUES"] = "coinbase,kraken"
        self.assertEqual(data_source_failures(configs), [])
        configs["livebox"]["CRYPTO_VENUES"] = "coinbase"
        failures = data_source_failures(configs)
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("livebox: DATA_SOURCE=none but CRYPTO_VENUES='coinbase'", failures[0])

    def test_replay_labels_may_repeat(self):
        self.assertEqual(
            data_source_failures(overlays(local="replay", ci="replay", livebox="none", prod="none")),
            [])


if __name__ == "__main__":
    unittest.main()
