"""Unit tests for check_required_secrets (operator request 2026-12-08: a
deploy fails when an armed workload's secret key is absent).

The overlay renders need kubectl; the rules are pure and tested here, on
base's own jobs.yaml with each CronJob armed the way an overlay arms it.
"""
import pathlib
import sys
import unittest

import yaml

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from check_required_secrets import ANNOTATION, lint, load, missing  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parent.parent


def base_jobs(armed=()):
    docs = [d for d in yaml.safe_load_all((ROOT / "deploy/k8s/base/jobs.yaml").read_text()) if d]
    for d in docs:
        if d["kind"] == "CronJob" and d["metadata"]["name"] in armed:
            d["spec"]["suspend"] = False
    return docs


# What the paper host's trading-secrets held at the 2026-12-08 deploy
# (names only): everything but SEC_USER_AGENT.
PAPER = {
    f"trading-secrets/{k}"
    for k in [
        "POSTGRES_PASSWORD", "ALPACA_KEY_ID", "ALPACA_SECRET_KEY", "MASSIVE_API_KEY",
        "FINNHUB_API_KEY", "FRED_API_KEY", "ANTHROPIC_API_KEY", "BOT_SERVICE_TOKEN",
    ]
}
ARMED_ON_DEVBOX = ("gap-stats", "universe-facts", "history-loader")


class Deploy(unittest.TestCase):
    def test_a_suspended_job_needs_nothing(self):
        self.assertEqual(missing(base_jobs(), set()), [])

    def test_the_paper_host_without_the_sec_contact_fails_on_universe_facts_only(self):
        self.assertEqual(
            missing(base_jobs(ARMED_ON_DEVBOX), PAPER),
            ["CronJob/universe-facts: trading-secrets/SEC_USER_AGENT"],
        )

    def test_with_the_contact_it_passes(self):
        present = PAPER | {"trading-secrets/SEC_USER_AGENT"}
        self.assertEqual(missing(base_jobs(ARMED_ON_DEVBOX), present), [])

    def test_a_secret_key_ref_is_required_without_any_annotation(self):
        present = PAPER - {"trading-secrets/POSTGRES_PASSWORD"}
        got = missing(base_jobs(("gap-stats",)), present)
        self.assertEqual(got, ["CronJob/gap-stats: trading-secrets/POSTGRES_PASSWORD"])

    def test_an_optional_ref_and_a_scaled_down_deployment_need_nothing(self):
        dep = {
            "kind": "Deployment",
            "metadata": {"name": "x", "annotations": {ANNOTATION: "s/A"}},
            "spec": {"replicas": 0, "template": {"spec": {"containers": [{"name": "x"}]}}},
        }
        opt = {
            "kind": "Deployment",
            "metadata": {"name": "y"},
            "spec": {"template": {"spec": {"containers": [{"name": "y", "env": [
                {"name": "T", "valueFrom": {"secretKeyRef": {"name": "s", "key": "T", "optional": True}}},
            ]}]}}},
        }
        self.assertEqual(missing([dep, opt], set()), [])
        dep["spec"]["replicas"] = 1
        self.assertEqual(missing([dep], set()), ["Deployment/x: s/A"])


class Input(unittest.TestCase):
    def test_a_json_list_reads_as_the_yaml_does(self):
        import json

        docs = base_jobs(ARMED_ON_DEVBOX)
        as_json = json.dumps({"apiVersion": "v1", "kind": "List", "items": docs})
        self.assertEqual(load(as_json), docs)
        self.assertEqual(missing(load(as_json), PAPER), missing(docs, PAPER))
        stream = "\n".join(json.dumps(d, indent=2) for d in docs)
        self.assertEqual(load(stream), docs)


class Lint(unittest.TestCase):
    def test_base_jobs_armed_declare_their_keys(self):
        self.assertEqual(lint(base_jobs(ARMED_ON_DEVBOX)), [])

    def test_an_armed_job_that_mounts_a_secret_must_declare(self):
        docs = base_jobs(("universe-facts",))
        for d in docs:
            d["metadata"].pop("annotations", None)
        got = lint(docs)
        self.assertEqual(len(got), 1, got)
        self.assertIn("CronJob/universe-facts", got[0])

    def test_a_malformed_word_is_refused(self):
        docs = base_jobs()
        docs[0]["metadata"]["annotations"][ANNOTATION] = "ALPACA_KEY_ID"
        self.assertEqual(len(lint(docs)), 1)


if __name__ == "__main__":
    unittest.main()
