"""Tests for scripts/assert_disarmed.py (#116). Run: python3 -m unittest scripts/test_assert_disarmed.py"""
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from assert_disarmed import decode_secret_value, findings  # noqa: E402

CM = {"trading-config-abc": {"SUBMIT_ENABLED": "false", "RECONCILE_ENABLED": "false"}}


def world(secret=None, **extra_cms):
    objs = {("configmap", k): v for k, v in {**CM, **extra_cms}.items()}
    if secret is not None:
        objs[("secret", "trading-secrets")] = secret
    return lambda kind, name: objs.get((kind, name))


def deploy(env=None, env_from=None, name="core-api"):
    c = {"name": name}
    c["envFrom"] = env_from if env_from is not None else [
        {"configMapRef": {"name": "trading-config-abc"}},
        {"secretRef": {"name": "trading-secrets", "optional": True}},
    ]
    if env is not None:
        c["env"] = env
    return {"kind": "Deployment", "metadata": {"name": name},
            "spec": {"template": {"spec": {"containers": [c]}}}}


class AssertDisarmed(unittest.TestCase):
    def test_disarmed_configmap_and_absent_optional_secret_pass(self):
        self.assertEqual(findings([deploy()], world()), [])

    def test_flag_in_secret_overrides_configmap(self):
        out = findings([deploy()], world(secret={"SUBMIT_ENABLED": "true", "ALPACA_KEY_ID": "x"}))
        self.assertEqual(out, ["deployment/core-api container core-api: SUBMIT_ENABLED=true (envFrom secret/trading-secrets)"])

    def test_an_allowed_flag_may_be_armed_by_the_overlay_configmap(self):
        lookup = world(**{"trading-config-abc": {"SUBMIT_ENABLED": "true"}})
        self.assertEqual(findings([deploy()], lookup, frozenset({"SUBMIT_ENABLED"})), [])

    def test_an_allowed_flag_armed_by_a_secret_is_still_a_finding(self):
        out = findings([deploy()], world(secret={"SUBMIT_ENABLED": "true"}), frozenset({"SUBMIT_ENABLED"}))
        self.assertEqual(len(out), 1)
        self.assertIn("envFrom secret/trading-secrets", out[0])

    def test_an_allowed_flag_armed_by_literal_env_is_still_a_finding(self):
        env = [{"name": "SUBMIT_ENABLED", "value": "true"}]
        self.assertEqual(len(findings([deploy(env=env)], world(), frozenset({"SUBMIT_ENABLED"}))), 1)

    def test_flags_not_allowed_stay_findings_on_an_armed_host(self):
        lookup = world(**{"trading-config-abc": {"SUBMIT_ENABLED": "true", "RECONCILE_ENABLED": "true"}})
        out = findings([deploy()], lookup, frozenset({"SUBMIT_ENABLED"}))
        self.assertEqual(out, ["deployment/core-api container core-api: RECONCILE_ENABLED=true (envFrom configmap/trading-config-abc)"])

    def test_secret_false_overrides_armed_configmap(self):
        lookup = world(secret={"SUBMIT_ENABLED": "false"}, **{"trading-config-abc": {"SUBMIT_ENABLED": "true"}})
        self.assertEqual(findings([deploy()], lookup), [])

    def test_literal_env_beats_envfrom(self):
        out = findings([deploy(env=[{"name": "RECONCILE_ENABLED", "value": "true"}])], world())
        self.assertIn("RECONCILE_ENABLED=true (literal env)", out[0])
        disarmed = deploy(env=[{"name": "SUBMIT_ENABLED", "value": "false"}])
        self.assertEqual(findings([disarmed], world(secret={"SUBMIT_ENABLED": "true"})), [])

    def test_env_value_from_secret_key(self):
        env = [{"name": "AGENT_SUBMIT_ENABLED", "valueFrom": {"secretKeyRef": {"name": "trading-secrets", "key": "ARM"}}}]
        out = findings([deploy(env=env)], world(secret={"ARM": "true"}))
        self.assertIn("AGENT_SUBMIT_ENABLED=true (env from secret/trading-secrets)", out[0])

    def test_envfrom_prefix_forms_the_flag_name(self):
        ef = [{"prefix": "SUBMIT_", "configMapRef": {"name": "arm"}}]
        out = findings([deploy(env_from=ef)], world(arm={"ENABLED": "true"}))
        self.assertIn("SUBMIT_ENABLED=true", out[0])

    def test_ambiguous_value_is_reported(self):
        out = findings([deploy()], world(secret={"BROKER_STREAM_ENABLED": "TRUE"}))
        self.assertIn("neither true nor false", out[0])

    def test_unresolvable_sources_fail_closed(self):
        field = [{"name": "SUBMIT_ENABLED", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}}]
        self.assertIn("cannot resolve", findings([deploy(env=field)], world())[0])
        missing = [{"configMapRef": {"name": "gone"}}]
        self.assertIn("required and does not exist", findings([deploy(env_from=missing)], world())[0])

    def test_init_containers_are_checked(self):
        d = deploy()
        d["spec"]["template"]["spec"]["initContainers"] = [
            {"name": "init", "env": [{"name": "SUBMIT_ENABLED", "value": "true"}]}]
        self.assertEqual(len(findings([d], world())), 1)

    def test_unrelated_keys_and_unreferenced_configmaps_ignored(self):
        lookup = world(**{"trading-config-old": {"SUBMIT_ENABLED": "true"}})
        self.assertEqual(findings([deploy(env=[{"name": "PGPASSWORD", "value": "x"}])], lookup), [])

    def test_cronjob_pod_template_is_checked(self):
        pod = deploy(env=[{"name": "SUBMIT_ENABLED", "value": "true"}])["spec"]
        cron = {"kind": "CronJob", "metadata": {"name": "c"}, "spec": {"jobTemplate": {"spec": pod}}}
        self.assertIn("cronjob/c container core-api: SUBMIT_ENABLED=true", findings([cron], world())[0])

    def test_a_finished_job_is_skipped_and_a_running_one_is_checked(self):
        # A gap-stats run keeps the template it was created from, including a
        # trading-config hash that may since have been deleted.
        stale = deploy(env_from=[{"configMapRef": {"name": "trading-config-gone"}}])["spec"]

        def job(conditions):
            return {"kind": "Job", "metadata": {"name": "gap-stats-1"}, "spec": stale,
                    "status": {"conditions": conditions}}

        for kind in ("Complete", "Failed"):
            done = job([{"type": kind, "status": "True"}])
            self.assertEqual(findings([done], world()), [], kind)
        running = job([{"type": "Complete", "status": "False"}])
        self.assertIn("trading-config-gone is required and does not exist",
                      findings([running], world())[0])
        self.assertIn("does not exist", findings([job([])], world())[0])

    def test_malformed_secret_fails_with_message_not_value(self):
        with self.assertRaises(SystemExit) as ctx:
            decode_secret_value("trading-secrets", "SUBMIT_ENABLED", "not*base64!")
        self.assertIn("SUBMIT_ENABLED is not valid base64", str(ctx.exception.code))
        self.assertNotIn("not*base64", str(ctx.exception.code))
        self.assertEqual(decode_secret_value("s", "k", "dHJ1ZQ=="), "true")


if __name__ == "__main__":
    unittest.main()
