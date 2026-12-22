"""Unit tests for check_overlay_policy's DATA_SOURCE rule (BACKLOG F-15), its
gap-stats rule (BACKLOG F-21a), its history-loader rule (DECISIONS 23, #257)
and its must-equal rule (PLAN B10; BOT_FOLLOWED_EQUITIES, DECISIONS 23, #261).

The overlay renders themselves need kubectl; the rule is pure and tested here.
"""
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from check_overlay_policy import (  # noqa: E402
    MUST_EQUAL,
    cronjob_enabled,
    data_source_failures,
    gap_stats_enabled,
    gap_stats_failures,
    history_loader_failures,
    factory_failures,
    levels_failures,
    must_equal_failures,
)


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


class LevelsAnalystRule(unittest.TestCase):
    ARMED = {
        "LEVELS_ANALYST_ENABLED": "true",
        "LEVELS_WORKER_ENABLED": "true",
        "LEVELS_RUN_CAP_USD": "0.25",
        "LEVELS_ANALYST_DAILY_COST_CAP_USD": "2",
        "LEVELS_LLM_PROVIDER": "anthropic",
        "LEVELS_LLM_PRICE_FRONTIER_IN_PER_1K": "0.004",
        "LEVELS_LLM_PRICE_FRONTIER_OUT_PER_1K": "0.02",
    }

    def configs(self, devbox):
        off = {"LEVELS_ANALYST_ENABLED": "false", "LEVELS_WORKER_ENABLED": "false"}
        out = {o: dict(off) for o in ["local", "ci", "livebox", "prod"]}
        out["devbox"] = devbox
        return out

    def test_todays_overlays_pass(self):
        self.assertEqual(levels_failures(self.configs(dict(self.ARMED))), [])

    def test_one_side_armed_alone_is_refused(self):
        half = dict(self.ARMED, LEVELS_WORKER_ENABLED="false")
        failures = levels_failures(self.configs(half))
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("armed together", failures[0])

    def test_an_armed_worker_needs_its_caps_and_prices(self):
        bare = {"LEVELS_ANALYST_ENABLED": "true", "LEVELS_WORKER_ENABLED": "true"}
        failures = levels_failures(self.configs(bare))
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("LEVELS_RUN_CAP_USD", failures[0])
        self.assertIn("LEVELS_LLM_PRICE_FRONTIER_OUT_PER_1K", failures[0])

    def test_only_the_paper_host_may_arm_it(self):
        for key in ("LEVELS_ANALYST_ENABLED", "LEVELS_WORKER_ENABLED"):
            self.assertEqual(MUST_EQUAL[key], ("false", {"devbox"}))


class FactoryCapRule(unittest.TestCase):
    LIVE = {"FACTORY_SCHEDULE_ENABLED": "true", "LLM_LIVE_ENABLED": "true"}

    def configs(self, **over):
        return {o: over.get(o, {}) for o in ["local", "ci", "devbox", "livebox", "prod"]}

    def test_a_live_factory_needs_its_cap_and_prices(self):
        failures = factory_failures(self.configs(devbox=dict(self.LIVE)))
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("FACTORY_RUN_CAP_USD", failures[0])
        self.assertIn("LLM_PRICE_CHEAP_OUT_PER_1K", failures[0])

    def test_a_mock_factory_and_the_laptop_are_exempt(self):
        mock = {"FACTORY_SCHEDULE_ENABLED": "true"}
        self.assertEqual(factory_failures(self.configs(devbox=mock, local=dict(self.LIVE))), [])


class GapStatsRule(unittest.TestCase):
    def armed(self, **submit):
        return {o: {"SUBMIT_ENABLED": v} for o, v in submit.items()}

    def test_todays_overlays_pass(self):
        # devbox arms submission and runs gap-stats; local arms it, exempt;
        # livebox, prod and ci arm nothing.
        configs = self.armed(local="true", devbox="true", livebox="false")
        configs.update({"ci": {}, "prod": {}})
        on = {"devbox": True}
        self.assertEqual(gap_stats_failures(configs, on), [])

    def test_arming_livebox_without_gap_stats_is_refused(self):
        failures = gap_stats_failures(self.armed(livebox="true", devbox="true"), {"devbox": True})
        self.assertEqual(len(failures), 1, failures)
        self.assertTrue(failures[0].startswith("livebox: SUBMIT_ENABLED=true"), failures)
        self.assertEqual(
            gap_stats_failures(self.armed(livebox="true"), {"livebox": True}), [])

    def test_the_cronjob_counts_only_when_rendered_unsuspended(self):
        job = {"kind": "CronJob", "metadata": {"name": "gap-stats"}, "spec": {"suspend": True}}
        self.assertFalse(gap_stats_enabled([job]))
        self.assertFalse(gap_stats_enabled([]))
        job["spec"]["suspend"] = False
        self.assertTrue(gap_stats_enabled([job]))
        del job["spec"]["suspend"]
        self.assertTrue(gap_stats_enabled([job]))



class HistoryLoaderRule(unittest.TestCase):
    def test_todays_overlays_pass(self):
        on = {"local": False, "ci": False, "devbox": True, "livebox": False, "prod": False}
        self.assertEqual(history_loader_failures(on), [])

    def test_running_it_on_livebox_is_refused(self):
        failures = history_loader_failures({"devbox": True, "livebox": True})
        self.assertEqual(len(failures), 1, failures)
        self.assertTrue(failures[0].startswith("livebox: the history-loader"), failures)

    def test_a_cronjob_counts_only_by_its_own_name(self):
        loader = {"kind": "CronJob", "metadata": {"name": "history-loader"}, "spec": {"suspend": False}}
        self.assertTrue(cronjob_enabled([loader], "history-loader"))
        self.assertFalse(cronjob_enabled([loader], "gap-stats"))
        loader["spec"]["suspend"] = True
        self.assertFalse(cronjob_enabled([loader], "history-loader"))


class MustEqualRule(unittest.TestCase):
    """DECISIONS 23: BOT_FOLLOWED_EQUITIES is armed on the paper host only."""

    @staticmethod
    def configs(**bot):
        base = {k: want for k, (want, _) in MUST_EQUAL.items()}
        return {o: {**base, "BOT_FOLLOWED_EQUITIES": v} for o, v in bot.items()}

    def test_armed_only_on_devbox_passes(self):
        self.assertEqual(must_equal_failures(self.configs(
            local="false", ci="false", devbox="true", livebox="false", prod="false")), [])

    def test_arming_livebox_is_refused(self):
        failures = must_equal_failures(self.configs(devbox="true", livebox="true"))
        self.assertEqual(len(failures), 1, failures)
        self.assertTrue(failures[0].startswith("BOT_FOLLOWED_EQUITIES"), failures)
        self.assertIn("livebox", failures[0])

    def test_dynamic_equities_are_armed_on_devbox_only(self):
        base = {k: want for k, (want, _) in MUST_EQUAL.items()}
        configs = {o: {**base, "BOT_FOLLOWED_EQUITIES": "true" if o == "devbox" else "false",
                       "SUBMIT_DYNAMIC_EQUITIES": v}
                   for o, v in {"devbox": "true", "livebox": "true", "prod": "false"}.items()}
        failures = must_equal_failures(configs)
        self.assertEqual(len(failures), 1, failures)
        self.assertTrue(failures[0].startswith("SUBMIT_DYNAMIC_EQUITIES"), failures)
        self.assertIn("livebox", failures[0])
        self.assertNotIn("devbox", failures[0].split("got")[1])

    def test_an_overlay_that_does_not_say_is_refused(self):
        configs = self.configs(devbox="true", prod="false")
        del configs["prod"]["BOT_FOLLOWED_EQUITIES"]
        failures = must_equal_failures(configs)
        self.assertEqual(len(failures), 1, failures)
        self.assertIn("prod", failures[0])


class TelegramRule(unittest.TestCase):
    """DECISIONS 25: the operator's phone is armed on the paper host only, and
    no overlay takes an action from it until slice 2 ships."""

    @staticmethod
    def configs():
        base = {k: want for k, (want, _) in MUST_EQUAL.items()}
        return {o: dict(base) for o in ["local", "ci", "devbox", "livebox", "prod"]}

    def test_the_bot_is_devbox_only(self):
        self.assertEqual(MUST_EQUAL["TELEGRAM_ENABLED"], ("false", {"devbox"}))
        configs = self.configs()
        configs["devbox"]["TELEGRAM_ENABLED"] = "true"
        self.assertEqual(must_equal_failures(configs), [])
        configs["livebox"]["TELEGRAM_ENABLED"] = "true"
        failures = must_equal_failures(configs)
        self.assertEqual(len(failures), 1, failures)
        self.assertTrue(failures[0].startswith("TELEGRAM_ENABLED"), failures)
        self.assertIn("livebox", failures[0])

    def test_arming_actions_even_on_devbox_is_refused(self):
        self.assertEqual(MUST_EQUAL["TELEGRAM_ACTIONS_ENABLED"], ("false", set()))
        configs = self.configs()
        configs["devbox"]["TELEGRAM_ENABLED"] = "true"
        configs["devbox"]["TELEGRAM_ACTIONS_ENABLED"] = "true"
        failures = must_equal_failures(configs)
        self.assertEqual(len(failures), 1, failures)
        self.assertTrue(failures[0].startswith("TELEGRAM_ACTIONS_ENABLED"), failures)
        self.assertIn("devbox", failures[0])


if __name__ == "__main__":
    unittest.main()
