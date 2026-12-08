#!/usr/bin/env python3
"""Every armed workload's secret keys exist before a deploy applies it.

Operator request 2026-12-08, after universe-facts was rebuilt on SEC EDGAR and
the deploy shipped it with `SEC_USER_AGENT: absent`: a deploy must fail, not
log, when an armed workload needs a key the host does not have. A CronJob's
missing key otherwise surfaces only when it fires, hours later, as a failed
run, and a Deployment's as a CrashLoopBackOff at "Wait for rollout".

A workload is ARMED when the overlay runs it: a CronJob not suspended, a
Deployment or StatefulSet with replicas other than 0, a bare Job. For each
armed workload the keys it requires are:

- every non-optional `secretKeyRef` in its pod spec (containers and init
  containers), which Kubernetes itself refuses to start a pod without; and
- the keys its manifest declares in the annotation
  `capybara/requires-secret-keys`, as `secret/KEY` words. `envFrom`
  mounts a whole Secret, so only the workload can say which of its keys
  the binary refuses to run without (`tools/universe-facts` bails on an
  unset `SEC_USER_AGENT`).

A key gated by a ConfigMap flag (core-api's ALPACA keys under SUBMIT_ENABLED,
idea-scout's under IDEA_SCOUT_ENABLED) stays with the flag checks in ci.yml's
credentials steps, which know the flags.

Two modes, both reading rendered manifests on stdin: `kubectl kustomize`
YAML (needs PyYAML, as in CI), or the JSON List of `kubectl create
--dry-run=client -o json` (stdlib only, as on the self-hosted deploy host):

  check_required_secrets.py --present FILE   (deploy, on the host)
      FILE lists the keys the namespace's Secrets hold, one `secret/KEY` per
      line (names only: no value ever reaches this script). Exits 1 naming
      every armed workload's missing key.

  check_required_secrets.py --lint           (CI, no cluster)
      Exits 1 when an armed CronJob mounts a Secret by `envFrom` and declares
      nothing, or an annotation word is not `secret/KEY`. Declaring is how
      the deploy check learns a new job's keys, so a new job cannot skip it.

A build/validation script, not a service: the same standing as
scripts/check_overlay_policy.py.
"""
import argparse
import json
import re
import sys

ANNOTATION = "capybara/requires-secret-keys"
WORD = re.compile(r"^[a-z0-9][a-z0-9.-]*/[A-Za-z_][A-Za-z0-9_]*$")


def pod_spec(doc):
    kind = doc.get("kind")
    spec = doc.get("spec") or {}
    if kind == "CronJob":
        return ((spec.get("jobTemplate") or {}).get("spec") or {}).get("template", {}).get("spec") or {}
    if kind in ("Deployment", "StatefulSet", "DaemonSet", "Job"):
        return (spec.get("template") or {}).get("spec") or {}
    return None


def armed(doc):
    kind = doc.get("kind")
    spec = doc.get("spec") or {}
    if kind == "CronJob":
        return not spec.get("suspend", False)
    if kind in ("Deployment", "StatefulSet"):
        return spec.get("replicas", 1) != 0
    return kind in ("DaemonSet", "Job")


def name(doc):
    return f"{doc.get('kind')}/{(doc.get('metadata') or {}).get('name')}"


def declared(doc):
    """The annotation's words, and any that are not `secret/KEY`."""
    raw = ((doc.get("metadata") or {}).get("annotations") or {}).get(ANNOTATION, "")
    words = raw.split()
    return words, [w for w in words if not WORD.match(w)]


def key_refs(spec):
    """Non-optional secretKeyRef words in every container and init container."""
    out = []
    for c in (spec.get("initContainers") or []) + (spec.get("containers") or []):
        for e in c.get("env") or []:
            ref = (e.get("valueFrom") or {}).get("secretKeyRef")
            if ref and not ref.get("optional", False):
                out.append(f"{ref['name']}/{ref['key']}")
    return out


def env_from_secrets(spec):
    out = set()
    for c in (spec.get("initContainers") or []) + (spec.get("containers") or []):
        for e in c.get("envFrom") or []:
            if "secretRef" in e:
                out.add(e["secretRef"]["name"])
    return out


def workloads(docs):
    for doc in docs:
        if isinstance(doc, dict) and pod_spec(doc) is not None and armed(doc):
            yield doc


def required(doc):
    words, _ = declared(doc)
    return sorted(set(key_refs(pod_spec(doc))) | set(words))


def missing(docs, present):
    """`workload: secret/KEY` for every armed workload's absent key."""
    out = []
    for doc in workloads(docs):
        for word in required(doc):
            if word not in present:
                out.append(f"{name(doc)}: {word}")
    return out


def lint(docs):
    out = []
    for doc in docs:
        if not isinstance(doc, dict) or pod_spec(doc) is None:
            continue
        words, bad = declared(doc)
        for w in bad:
            out.append(f"{name(doc)}: annotation word '{w}' is not secret/KEY")
        if (
            doc.get("kind") == "CronJob"
            and armed(doc)
            and env_from_secrets(pod_spec(doc))
            and not words
        ):
            out.append(
                f"{name(doc)}: armed, mounts {sorted(env_from_secrets(pod_spec(doc)))} "
                f"by envFrom, and declares no {ANNOTATION}"
            )
    return out


def load(text):
    """Manifests from JSON (a List, or objects one after another, as kubectl
    prints either way), else from YAML documents."""
    if text.lstrip().startswith("{"):
        out, i, dec = [], 0, json.JSONDecoder()
        while True:
            while i < len(text) and text[i].isspace():
                i += 1
            if i >= len(text):
                return out
            doc, i = dec.raw_decode(text, i)
            out.extend(doc.get("items", []) if doc.get("kind") == "List" else [doc])
    import yaml  # CI only; the deploy host sends JSON

    return [d for d in yaml.safe_load_all(text) if d]


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = p.add_mutually_exclusive_group(required=True)
    mode.add_argument("--present", metavar="FILE")
    mode.add_argument("--lint", action="store_true")
    args = p.parse_args(argv)
    docs = load(sys.stdin.read())

    if args.lint:
        failures = lint(docs)
        for f in failures:
            print(f"::error::{f}")
        if not failures:
            print(f"every armed CronJob that mounts a Secret declares {ANNOTATION}")
        return 1 if failures else 0

    with open(args.present) as fh:
        present = {line.strip() for line in fh if line.strip()}
    failures = missing(docs, present)
    for doc in workloads(docs):
        req = required(doc)
        if req:
            print(f"{name(doc)} needs {' '.join(req)}")
    if failures:
        for f in failures:
            print(f"::error::armed workload lacks a secret key -- {f}")
        print(
            "::error::add the key under GitHub -> Settings -> Environments -> "
            "capybara-paper -> Environment secrets (the credentials steps write it "
            "into the cluster), or disarm the workload in the overlay."
        )
        return 1
    print("every armed workload's secret keys are present")
    return 0


if __name__ == "__main__":
    sys.exit(main())
