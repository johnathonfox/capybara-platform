#!/usr/bin/env python3
"""CI gate: the contracts/ directory must always be internally valid."""
import json
import sys
from pathlib import Path

import jsonschema
import yaml

ROOT = Path(__file__).resolve().parents[1]
fail = 0

schema = json.loads((ROOT / "contracts/schemas/strategy_spec.schema.json").read_text())
jsonschema.Draft202012Validator.check_schema(schema)
print("ok: strategy_spec.schema.json is valid draft 2020-12")

for example in sorted((ROOT / "contracts/schemas/examples").glob("*.json")):
    spec = json.loads(example.read_text())
    try:
        jsonschema.validate(spec, schema, cls=jsonschema.Draft202012Validator)
        print(f"ok: example {example.name} validates")
    except jsonschema.ValidationError as e:
        print(f"FAIL: {example.name}: {e.message}")
        fail = 1

schema_v2 = json.loads((ROOT / "contracts/schemas/strategy_spec_v0.2.schema.json").read_text())
jsonschema.Draft202012Validator.check_schema(schema_v2)
print("ok: strategy_spec_v0.2.schema.json is valid draft 2020-12")

for example in sorted((ROOT / "contracts/schemas/examples/v0.2").glob("*.json")):
    spec = json.loads(example.read_text())
    try:
        jsonschema.validate(spec, schema_v2, cls=jsonschema.Draft202012Validator)
        print(f"ok: example v0.2/{example.name} validates")
    except jsonschema.ValidationError as e:
        print(f"FAIL: v0.2/{example.name}: {e.message}")
        fail = 1

schema_scan = json.loads((ROOT / "contracts/schemas/scan_spec_v0.1.schema.json").read_text())
jsonschema.Draft202012Validator.check_schema(schema_scan)
print("ok: scan_spec_v0.1.schema.json is valid draft 2020-12")
scan_names = set()
for preset in sorted((ROOT / "contracts/scans").glob("*.json")):
    spec = json.loads(preset.read_text())
    try:
        jsonschema.validate(spec, schema_scan, cls=jsonschema.Draft202012Validator)
        if spec["name"] != preset.stem:
            raise jsonschema.ValidationError(f"name {spec['name']!r} is not the file's stem")
        if spec["name"] in scan_names:
            raise jsonschema.ValidationError(f"duplicate scan name {spec['name']!r}")
        scan_names.add(spec["name"])
        print(f"ok: scan preset {preset.name} validates")
    except jsonschema.ValidationError as e:
        print(f"FAIL: scans/{preset.name}: {e.message}")
        fail = 1

schema_idea = json.loads((ROOT / "contracts/schemas/trade_idea_v0.1.schema.json").read_text())
jsonschema.Draft202012Validator.check_schema(schema_idea)
print("ok: trade_idea_v0.1.schema.json is valid draft 2020-12")

for example in sorted((ROOT / "contracts/schemas/examples/trade_idea").glob("*.json")):
    idea = json.loads(example.read_text())
    try:
        jsonschema.validate(idea, schema_idea, cls=jsonschema.Draft202012Validator)
        print(f"ok: example trade_idea/{example.name} validates")
    except jsonschema.ValidationError as e:
        print(f"FAIL: trade_idea/{example.name}: {e.message}")
        fail = 1

reg = yaml.safe_load((ROOT / "contracts/registry/instruments.yaml").read_text())
ids = [i["id"] for i in reg["instruments"]]
if len(ids) != len(set(ids)):
    print("FAIL: duplicate instrument ids")
    fail = 1
for inst in reg["instruments"]:
    assert inst["asset_class"] in ("us_equity", "crypto"), inst["id"]
    assert inst.get("venues"), f"{inst['id']} has no venues"
    # DECISIONS 33: optional, boolean; absent means the factory may use it.
    if "factory" in inst and not isinstance(inst["factory"], bool):
        print(f"FAIL: {inst['id']} factory must be true or false")
        fail = 1
    # DECISIONS 20: a static equity's id must be what the synthetic SYM.US
    # rule would give its alpaca symbol (mirrors RegistryError::EquityIdMismatch).
    alpaca = inst["venues"].get("alpaca")
    if inst["asset_class"] == "us_equity" and alpaca:
        expected = f"{alpaca['symbol']}.US"
        if inst["id"] != expected:
            print(f"FAIL: {inst['id']} must be {expected} (alpaca symbol + .US)")
            fail = 1
print(f"ok: instruments.yaml — {len(ids)} instruments, unique ids, venues present")

sys.exit(fail)
