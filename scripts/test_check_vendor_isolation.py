"""Unit tests for check_vendor_isolation.violations (BACKLOG F-16)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from check_vendor_isolation import NO_VENDOR, violations  # noqa: E402


def clean():
    trees = {pkg: {"common", "serde"} for pkg in NO_VENDOR}
    trees.update({
        "agent-runner": {"common", "llm", "backtester"},
        "core-api": {"alpaca-rs-client", "marketdata"},
        "idea-scout": {"context-sources", "massive-rs"},
        "bank-sync": {"plaid-client-rs", "common"},
        "llm": {"reqwest"},
    })
    return trees


class Violations(unittest.TestCase):
    def test_the_current_shape_passes(self):
        self.assertEqual(violations(clean()), [])

    def test_a_broker_client_in_a_forbidden_crate_fails(self):
        for vendor in ("alpaca-rs-client", "massive-rs", "finnhub-client-rs",
                       "fred-client-rs", "context-sources"):
            trees = clean()
            trees["bot-runtime"].add(vendor)
            self.assertEqual(len(violations(trees)), 1, vendor)

    def test_core_api_and_idea_scout_may_link_vendors(self):
        self.assertEqual(violations(clean()), [])

    def test_llm_outside_agent_runner_fails(self):
        trees = clean()
        trees["gateway"].add("llm")
        self.assertEqual(violations(trees),
                         ["gateway links llm (only agent-runner may call an LLM)"])

    def test_plaid_outside_bank_sync_fails_even_in_core_api(self):
        trees = clean()
        trees["core-api"].add("plaid-client-rs")
        self.assertEqual(violations(trees),
                         ["core-api links plaid-client-rs (only bank-sync may reach Plaid)"])
        trees = clean()
        trees["agent-runner"].add("plaid-client-rs")
        self.assertEqual(len(violations(trees)), 2)  # vendor rule and Plaid rule

    def test_telegram_bot_is_held_to_the_rule(self):
        self.assertIn("telegram-bot", NO_VENDOR)
        trees = clean()
        trees["telegram-bot"].add("alpaca-rs-client")
        self.assertEqual(violations(trees),
                         ["telegram-bot links alpaca-rs-client (must never reach a broker or vendor)"])

    def test_a_renamed_forbidden_crate_is_reported_not_skipped(self):
        trees = clean()
        del trees["mcp-server"]
        self.assertTrue(any("mcp-server: not in the workspace" in f for f in violations(trees)))


if __name__ == "__main__":
    unittest.main()
