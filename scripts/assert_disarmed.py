#!/usr/bin/env python3
"""Assert that no workload in a namespace is armed to trade (#116).

The deploy job's earlier check grepped the ConfigMaps a workload referenced for
`"SUBMIT_ENABLED": "true"`. That is not what a container sees. Every workload
lists `envFrom: [trading-config, trading-secrets]`, where a later source wins,
and a literal `env:` entry beats both -- so an arming flag in the hand-edited
`trading-secrets`, or written straight into a manifest, came up armed while
the step printed "confirmed disarmed".

This resolves each flag the way the kubelet does, per container:
  1. `envFrom` sources in order (ConfigMap or Secret, honouring `prefix`),
     each later source overriding an earlier one;
  2. then `env:` entries in order -- a literal `value`, or a `valueFrom`
     ConfigMap/Secret key -- overriding everything above.
A flag is armed when its effective value is `true`, which is exactly what
`common::config::env_parse::<bool>` accepts. Any other value that is not
`false` is reported too: the services would read it as the default (false),
but a config nobody can read at a glance is not "confirmed disarmed".

Fails closed: no workloads, a flag sourced from something it cannot read (a
missing non-optional object, a `fieldRef`), or a kubectl failure all exit 1.
Unreferenced ConfigMaps are never inspected, so the orphaned hashed ConfigMaps
`kubectl apply` leaves behind cannot fail a deploy. Secret VALUES are never
printed; only flag names and where they came from.

Finished Jobs (Complete or Failed) are skipped. A CronJob's runs keep a copy
of the template they were created from, including a superseded
`trading-config-<hash>` that may since have been deleted; a finished Job can
never start another pod, so what it references arms nothing. Running Jobs and
the CronJob itself (the template the next run copies) are still checked.

Not modelled: `$(OTHER_VAR)` expansion inside a literal `env:` value. Such a
flag is reported as "neither true nor false", which blocks rather than hides.

Usage: assert_disarmed.py <namespace>. A deploy check, not a service -- the
same standing as scripts/validate_contracts.py.
"""
import base64
import json
import subprocess
import sys

FLAGS = (
    "SUBMIT_ENABLED",
    "BROKER_STREAM_ENABLED",
    "RECONCILE_ENABLED",
    "ALPACA_CRYPTO_ENABLED",
    "AGENT_SUBMIT_ENABLED",
)
SOURCES = (("configmap", "configMap"), ("secret", "secret"))


class Unreadable(Exception):
    """A flag's source is in the spec but its value cannot be determined."""


def containers(workload: dict) -> list:
    spec = workload["spec"]
    if workload["kind"] == "CronJob":
        spec = spec["jobTemplate"]["spec"]
    spec = spec["template"]["spec"]
    return spec.get("initContainers", []) + spec.get("containers", [])


def resolve(container: dict, lookup) -> dict:
    """{flag: (value, origin)} for each FLAG set in `container`'s environment.

    `lookup(kind, name)` returns the object's decoded `data` dict, or None when
    the object does not exist.
    """
    effective = {}
    for src in container.get("envFrom", []):
        for kind, field in SOURCES:
            ref = src.get(field + "Ref")
            if ref is None:
                continue
            data = lookup(kind, ref["name"])
            if data is None:
                if ref.get("optional"):
                    continue
                raise Unreadable(f"envFrom {kind}/{ref['name']} is required and does not exist")
            for key, value in data.items():
                name = src.get("prefix", "") + key
                if name in FLAGS:
                    effective[name] = (value, f"envFrom {kind}/{ref['name']}")
    for entry in container.get("env", []):
        name = entry["name"]
        if name not in FLAGS:
            continue
        if "valueFrom" not in entry:
            effective[name] = (entry.get("value", ""), "literal env")
            continue
        effective.pop(name, None)
        for kind, field in SOURCES:
            ref = entry["valueFrom"].get(field + "KeyRef")
            if ref is None:
                continue
            data = lookup(kind, ref["name"])
            if data is not None and ref["key"] in data:
                effective[name] = (data[ref["key"]], f"env from {kind}/{ref['name']}")
            elif not ref.get("optional"):
                raise Unreadable(f"{name} from {kind}/{ref['name']}:{ref['key']} cannot be read")
            break
        else:
            raise Unreadable(f"{name} uses a valueFrom this check cannot resolve")
    return effective


# The only place an ALLOWED flag may be armed from: the overlay's generated
# ConfigMap. A flag armed by a Secret, a literal `env:` value or any other
# ConfigMap is still a finding -- that is the #116 hole this check exists for.
CONFIG_ORIGIN_PREFIX = "envFrom configmap/trading-config-"


def finished(workload: dict) -> bool:
    """A Job that has completed or failed, which can never start another pod."""
    if workload.get("kind") != "Job":
        return False
    conditions = (workload.get("status") or {}).get("conditions") or []
    return any(c.get("type") in ("Complete", "Failed") and c.get("status") == "True"
               for c in conditions)


def findings(workloads: list, lookup, allowed: frozenset = frozenset()) -> list:
    """Every armed, ambiguous or unreadable flag. Empty means disarmed.

    `allowed` names flags the overlay arms on purpose (an armed host such as
    devbox since 2026-10-03). Those may be `true`, but only when the effective
    value comes from the overlay's `trading-config-*` ConfigMap.
    """
    out = []
    for w in workloads:
        if finished(w):
            continue
        for c in containers(w):
            where = f"{w['kind'].lower()}/{w['metadata']['name']} container {c['name']}"
            try:
                effective = resolve(c, lookup)
            except Unreadable as e:
                out.append(f"{where}: {e}")
                continue
            for flag, (value, origin) in sorted(effective.items()):
                if value == "true" and flag in allowed and origin.startswith(CONFIG_ORIGIN_PREFIX):
                    continue
                if value == "true":
                    out.append(f"{where}: {flag}=true ({origin})")
                elif value != "false":
                    out.append(f"{where}: {flag} is neither true nor false ({origin})")
    return out


def kubectl_json(namespace: str, *args: str):
    proc = subprocess.run(
        ["kubectl", "-n", namespace, "get", *args, "-o", "json"],
        capture_output=True, text=True,
    )
    if proc.returncode != 0:
        if "NotFound" in proc.stderr:
            return None
        raise SystemExit(f"::error::kubectl get {' '.join(args)} failed: {proc.stderr.strip()}")
    return json.loads(proc.stdout)


def decode_secret_value(secret: str, key: str, value: str) -> str:
    try:
        return base64.b64decode(value, validate=True).decode("utf-8", "replace")
    except ValueError:
        # binascii.Error is a ValueError. Name the key, never the value.
        raise SystemExit(f"::error::secret/{secret} key {key} is not valid base64")


def cluster_lookup(namespace: str):
    cache = {}

    def lookup(kind, name):
        if (kind, name) not in cache:
            obj = kubectl_json(namespace, kind, name)
            data = None if obj is None else (obj.get("data") or {})
            if data is not None and kind == "secret":
                data = {k: decode_secret_value(name, k, v) for k, v in data.items()}
            cache[(kind, name)] = data
        return cache[(kind, name)]

    return lookup


def main() -> int:
    args = sys.argv[1:]
    allowed = frozenset()
    if len(args) == 3 and args[1] == "--armed-by-overlay":
        allowed = frozenset(f for f in args[2].split(",") if f)
        unknown = allowed - set(FLAGS)
        if unknown:
            print(f"unknown flag(s): {', '.join(sorted(unknown))}", file=sys.stderr)
            return 2
        args = args[:1]
    if len(args) != 1:
        print("usage: assert_disarmed.py <namespace> [--armed-by-overlay FLAG,FLAG]", file=sys.stderr)
        return 2
    ns = args[0]
    workloads = (kubectl_json(ns, "deploy,sts,ds,job,cronjob") or {}).get("items", [])
    if not workloads:
        print(f"::error::no workloads in namespace {ns}; refusing to report 'disarmed' on an empty search")
        return 1
    bad = findings(workloads, cluster_lookup(ns), allowed)
    if bad:
        print(f"::error::{ns} is ARMED or cannot be proven disarmed:")
        for line in bad:
            print(f"::error::  {line}")
        return 1
    live = [w for w in workloads if not finished(w)]
    n = sum(len(containers(w)) for w in live)
    armed = f"; armed only by the overlay: {', '.join(sorted(allowed))}" if allowed else ""
    done = len(workloads) - len(live)
    skipped = f"; {done} finished job(s) skipped" if done else ""
    print(f"confirmed disarmed: {len(live)} workload(s), {n} container(s); "
          f"effective env resolved for {', '.join(FLAGS)}{armed}{skipped}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
