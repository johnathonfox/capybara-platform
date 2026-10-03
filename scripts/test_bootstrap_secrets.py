#!/usr/bin/env python3
"""Regression tests for deploy/k3d/bootstrap.sh's trading-secrets handling (#117).

The script runs for real, but with stub `kubectl` and `k3d` first on PATH, so no
cluster is ever touched. The kubectl stub keeps a tiny state file standing in for
the cluster's `trading-secrets` Secret and models what matters here: `kubectl
apply`'s three-way merge DELETES a key that the previous apply wrote and this
apply omits. That is the mechanism by which a re-run without `.env` sourced
wiped the vendor keys.

Every credential in these tests is a fake. Even so, neither stub ever writes a
secret value to its log: `--from-literal=KEY=value` is logged as `KEY=<redacted>`
and applied manifests are logged as key names only, so the evidence these tests
leave behind is safe to paste.

Run: python3 -m unittest scripts/test_bootstrap_secrets.py
"""
import base64
import json
import os
import shutil
import subprocess
import tempfile
import textwrap
import unittest

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BOOTSTRAP = os.path.join(REPO_ROOT, "deploy", "k3d", "bootstrap.sh")

STUB = textwrap.dedent(
    r'''
    #!/usr/bin/env python3
    import base64, json, os, sys

    STATE, LOG = os.environ["STUB_STATE"], os.environ["STUB_LOG"]
    tool, args = os.path.basename(sys.argv[0]), sys.argv[1:]

    def load():
        try:
            with open(STATE) as f:
                return json.load(f)
        except FileNotFoundError:
            return {"cluster": False, "secret": None}

    def save(s):
        with open(STATE, "w") as f:
            json.dump(s, f)

    def log(line):
        with open(LOG, "a") as f:
            f.write(line + "\n")

    def redacted(argv):
        out = []
        for a in argv:
            if a.startswith("--from-literal="):
                key = a[len("--from-literal="):].split("=", 1)[0]
                a = "--from-literal=" + key + "=<redacted>"
            out.append(a)
        return " ".join(out)

    log(tool + " " + redacted(args))
    state = load()

    if tool == "k3d":
        if args[:2] == ["cluster", "list"]:
            print("NAME SERVERS AGENTS LOADBALANCER")
            if state["cluster"]:
                print("capybara 1/1 1/1 true")
        elif args[:2] == ["cluster", "create"]:
            state["cluster"] = True
            save(state)
        sys.exit(0)

    # kubectl. Drop `-n <ns>` so the verb is args[0].
    while "-n" in args:
        i = args.index("-n")
        del args[i:i + 2]
    dry_run = "--dry-run=client" in args

    if args[:1] == ["create"] and dry_run:
        if args[1] == "secret":
            data = {}
            for a in args:
                if a.startswith("--from-literal="):
                    k, v = a[len("--from-literal="):].split("=", 1)
                    data[k] = base64.b64encode(v.encode()).decode()
            print(json.dumps({"kind": "Secret", "metadata": {"name": args[3]}, "data": data}))
        else:
            print(json.dumps({"kind": args[1].capitalize(), "metadata": {"name": args[2]}}))
        sys.exit(0)

    if args[:1] == ["apply"]:
        manifest = json.loads(sys.stdin.read())
        if manifest["kind"] == "Secret":
            new = manifest.get("data", {})
            old = state["secret"] or {"data": {}, "last_applied": []}
            data = dict(old["data"])
            # Three-way merge: a key the LAST apply wrote and this one omits is deleted.
            for k in old["last_applied"]:
                if k not in new:
                    data.pop(k, None)
            data.update(new)
            state["secret"] = {"data": data, "last_applied": sorted(new)}
            save(state)
            log("  applied Secret keys: " + " ".join(sorted(new)))
        sys.exit(0)

    if args[:3] == ["get", "secret", "trading-secrets"]:
        if os.environ.get("STUB_GET_FAIL"):
            # A read failure that is NOT NotFound: the Secret may well exist.
            sys.stderr.write("The connection to the server 127.0.0.1:6443 was refused\n")
            sys.exit(1)
        if state["secret"] is None:
            sys.stderr.write('Error from server (NotFound): secrets "trading-secrets" not found\n')
            sys.exit(1)
        data = state["secret"]["data"]
        out = args[args.index("-o") + 1]
        if out.startswith("jsonpath={.data.") and out.endswith("}"):
            sys.stdout.write(data.get(out[len("jsonpath={.data."):-1], ""))
        elif out.startswith("go-template=") and "{{$v}}" in out:
            sys.stdout.write("".join(k + " " + data[k] + "\n" for k in sorted(data)))
        elif out.startswith("go-template="):
            sys.stdout.write("".join(k + "\n" for k in sorted(data)))
        else:
            sys.stderr.write("stub: unsupported output " + out + "\n")
            sys.exit(2)
        sys.exit(0)

    if args[:2] == ["get", "deploy"]:
        sys.exit(1)  # no agent-runner in the stub cluster
    sys.exit(0)  # namespace/configmap reads, rollout: nothing to model
    '''
).lstrip()

# The env vars bootstrap.sh reads. Scrubbed from every run so a developer's own
# shell (or a sourced .env) can never leak into a test.
ENV_KEYS = (
    "POSTGRES_PASSWORD", "BOT_SERVICE_TOKEN", "MCP_API_TOKEN",
    "ALPACA_KEY_ID", "ALPACA_SECRET_KEY",
    "ANTHROPIC_API_KEY", "DEEPSEEK_API_KEY", "MOONSHOT_API_KEY",
    "MASSIVE_API_KEY", "FINNHUB_API_KEY", "FRED_API_KEY",
)

VENDOR = {
    "ALPACA_KEY_ID": "fake-alpaca-key-id-1",
    "ALPACA_SECRET_KEY": "fake-alpaca-secret-1",
    "ANTHROPIC_API_KEY": "fake-anthropic-1",
    "DEEPSEEK_API_KEY": "fake-deepseek-1",
    "MOONSHOT_API_KEY": "fake-moonshot-1",
    "MASSIVE_API_KEY": "fake-massive-1",
    "FINNHUB_API_KEY": "fake-finnhub-1",
    "FRED_API_KEY": "fake-fred-1",
}


class BootstrapSecrets(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="bootstrap117-")
        self.addCleanup(shutil.rmtree, self.tmp)
        bin_dir = os.path.join(self.tmp, "bin")
        os.mkdir(bin_dir)
        stub = os.path.join(bin_dir, "stub.py")
        with open(stub, "w") as f:
            f.write(STUB)
        os.chmod(stub, 0o755)
        for tool in ("kubectl", "k3d"):
            os.symlink(stub, os.path.join(bin_dir, tool))
        self.state = os.path.join(self.tmp, "state.json")
        self.log = os.path.join(self.tmp, "stub.log")
        self.bin_dir = bin_dir
        self.script = BOOTSTRAP

    def use_overlay(self, overlay_text):
        """Run a copy of bootstrap.sh inside a repo-shaped tree whose local
        overlay is `overlay_text` (the script locates both relative to itself)."""
        root = os.path.join(self.tmp, "repo")
        for rel in ("deploy/k3d", "deploy/k8s/overlays/local", "scripts"):
            os.makedirs(os.path.join(root, rel), exist_ok=True)
        shutil.copy(BOOTSTRAP, os.path.join(root, "deploy/k3d/bootstrap.sh"))
        with open(os.path.join(root, "deploy/k8s/overlays/local/kustomization.yaml"), "w") as f:
            f.write(overlay_text)
        sync = os.path.join(root, "scripts/sync-agent-configmaps.sh")
        with open(sync, "w") as f:
            f.write("#!/usr/bin/env bash\nexit 0\n")
        os.chmod(sync, 0o755)
        self.script = os.path.join(root, "deploy/k3d/bootstrap.sh")

    def run_bootstrap(self, **env_vars):
        env = {k: v for k, v in os.environ.items() if k not in ENV_KEYS}
        env.update(
            PATH=self.bin_dir + os.pathsep + os.environ["PATH"],
            KUBECONFIG=os.path.join(self.tmp, "kubeconfig"),  # never the real one
            STUB_STATE=self.state,
            STUB_LOG=self.log,
        )
        env.update(env_vars)
        return subprocess.run(
            ["bash", self.script], env=env, capture_output=True, text=True, timeout=60
        )

    def applies(self):
        try:
            with open(self.log) as f:
                return sum("applied Secret keys" in line for line in f)
        except FileNotFoundError:
            return 0

    def seed(self, **values):
        """Write stored keys straight into the stub cluster, exact bytes."""
        with open(self.state) as f:
            state = json.load(f)
        for k, v in values.items():
            state["secret"]["data"][k] = base64.b64encode(v.encode()).decode()
            state["secret"]["last_applied"].append(k)
        with open(self.state, "w") as f:
            json.dump(state, f)

    def stored(self):
        with open(self.state) as f:
            secret = json.load(f)["secret"]
        if secret is None:
            return None
        return {k: base64.b64decode(v).decode() for k, v in secret["data"].items()}

    def assert_same_secret(self, after, before):
        # Compare without letting unittest print a diff of the values.
        changed = sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))
        self.assertEqual(changed, [], "keys lost or changed")

    def assert_ok(self, proc):
        self.assertEqual(proc.returncode, 0, "bootstrap failed:\n" + proc.stderr[-2000:])

    def assert_no_value_printed(self, proc, values):
        with open(self.log) as f:
            logged = f.read()
        for v in values:
            for where, text in (("stdout", proc.stdout), ("stderr", proc.stderr), ("stub log", logged)):
                self.assertFalse(v in text, f"a secret value reached {where}")  # never echo it

    def test_first_bootstrap_without_optional_keys_creates_the_secret(self):
        proc = self.run_bootstrap()
        self.assert_ok(proc)
        stored = self.stored()
        self.assertIsNotNone(stored, "trading-secrets was never applied")
        for key in ("POSTGRES_PASSWORD", "PGPASSWORD", "BOT_SERVICE_TOKEN", "MCP_API_TOKEN"):
            self.assertTrue(stored.get(key), key)
        self.assertEqual(stored["PGPASSWORD"], stored["POSTGRES_PASSWORD"])
        for key in VENDOR:
            self.assertNotIn(key, stored)

    def test_rerun_without_env_keeps_every_stored_key(self):
        self.assert_ok(self.run_bootstrap(**VENDOR))
        first = self.stored()
        proc = self.run_bootstrap()
        self.assert_ok(proc)
        self.assert_same_secret(self.stored(), first)
        self.assert_no_value_printed(proc, list(first.values()))

    def test_rerun_with_empty_env_values_keeps_every_stored_key(self):
        # `.env` files with `KEY=` lines export empty strings, not unset vars.
        self.assert_ok(self.run_bootstrap(**VENDOR))
        first = self.stored()
        self.assert_ok(self.run_bootstrap(**{k: "" for k in ENV_KEYS}))
        self.assert_same_secret(self.stored(), first)

    def test_rerun_with_a_new_value_rotates_only_that_key(self):
        self.assert_ok(self.run_bootstrap(**VENDOR))
        first = self.stored()
        self.assert_ok(self.run_bootstrap(
            ALPACA_KEY_ID="fake-alpaca-key-id-2", ALPACA_SECRET_KEY="fake-alpaca-secret-2"))
        after = self.stored()
        self.assertEqual(after["ALPACA_KEY_ID"], "fake-alpaca-key-id-2")
        self.assertEqual(after["ALPACA_SECRET_KEY"], "fake-alpaca-secret-2")
        self.assert_same_secret(
            {k: v for k, v in after.items() if not k.startswith("ALPACA_")},
            {k: v for k, v in first.items() if not k.startswith("ALPACA_")})

    def test_half_an_alpaca_pair_in_env_never_mixes_with_the_stored_pair(self):
        self.assert_ok(self.run_bootstrap(**VENDOR))
        self.first_vendor_run = self.stored()
        proc = self.run_bootstrap(ALPACA_KEY_ID="fake-alpaca-key-id-2")
        self.assert_ok(proc)
        after = self.stored()
        self.assert_same_secret(after, self.first_vendor_run)
        self.assertIn("ALPACA_SECRET_KEY", proc.stdout + proc.stderr)

    def test_a_key_the_script_does_not_manage_survives_a_rerun(self):
        self.assert_ok(self.run_bootstrap())
        self.seed(EXTRA_OPERATOR_KEY="fake-extra")  # as if applied by hand
        self.assert_ok(self.run_bootstrap())
        self.assertEqual(self.stored().get("EXTRA_OPERATOR_KEY"), "fake-extra")

    def test_missing_broker_keys_are_named_when_the_local_overlay_arms_reconcile(self):
        proc = self.run_bootstrap()
        self.assert_ok(proc)
        out = proc.stdout + proc.stderr
        self.assertIn("ALPACA_KEY_ID", out)
        self.assertIn("ALPACA_SECRET_KEY", out)
        self.assertIn("RECONCILE_ENABLED", out)

    def test_a_failed_read_aborts_and_applies_nothing(self):
        # A read failure that is not NotFound (API down, expired context, RBAC)
        # must never be taken for "nothing stored": that apply would delete keys.
        self.assert_ok(self.run_bootstrap(**VENDOR))
        self.seed(EXTRA_OPERATOR_KEY="fake-extra")
        before, applies = self.stored(), self.applies()
        proc = self.run_bootstrap(STUB_GET_FAIL="1")
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(self.applies(), applies, "a Secret was applied after a failed read")
        self.assert_same_secret(self.stored(), before)
        self.assertIn("could not read the existing trading-secrets", proc.stderr)
        self.assert_no_value_printed(proc, list(before.values()))

    def test_stored_values_are_carried_forward_byte_for_byte(self):
        # `$(...)` strips trailing newlines; a carried-forward key must not lose them.
        self.assert_ok(self.run_bootstrap(**VENDOR))
        self.seed(ANTHROPIC_API_KEY="fake-anthropic\n", EXTRA_OPERATOR_KEY="fake-extra\n\n",
                  POSTGRES_PASSWORD="fake-pg\n", PGPASSWORD="fake-pg\n")
        before = self.stored()
        self.assert_ok(self.run_bootstrap())
        self.assert_same_secret(self.stored(), before)

    def test_values_never_reach_kubectl_argv(self):
        self.assert_ok(self.run_bootstrap(**VENDOR))
        with open(self.log) as f:
            logged = f.read()
        self.assertNotIn("--from-literal", logged)

    def test_the_moonshot_alias_is_warned_like_kimi(self):
        for provider, warned in (("kimi", True), ("moonshot", True), ("anthropic", False)):
            with self.subTest(provider=provider):
                self.use_overlay(f"configMapGenerator:\n  - literals:\n      - LLM_PROVIDER={provider}\n")
                proc = self.run_bootstrap(ANTHROPIC_API_KEY="fake-anthropic-1")
                self.assert_ok(proc)
                self.assertEqual("MOONSHOT_API_KEY is missing" in proc.stderr, warned, proc.stderr[-500:])


if __name__ == "__main__":
    unittest.main()
