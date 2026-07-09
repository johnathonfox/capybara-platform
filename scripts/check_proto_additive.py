#!/usr/bin/env python3
"""CI gate: wire-schema changes within a version must be additive-only.

CLAUDE.md rule: changes inside a topic version (e.g. `market.v1`) may only add
fields, messages, enums, or enum values — never remove, renumber, rename, or
retype an existing one. A breaking change mints a new version beside the old.

This encodes that rule as a checked-in lock. We ask `protoc` for a descriptor
set (so parsing is Google's, not ours) and reduce it to the wire-significant
facts: per message, field number -> (name, type, label, type_name); per enum,
value number -> name. `--check` (default) fails if any locked entry disappeared
or changed; additions pass. `--update` rewrites the lock — run it only when you
deliberately mint a new version.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from google.protobuf import descriptor_pb2

ROOT = Path(__file__).resolve().parents[1]
PROTO_DIR = ROOT / "contracts/proto"
LOCK_PATH = PROTO_DIR / "schema.lock.json"

_FieldProto = descriptor_pb2.FieldDescriptorProto


def _type_name(value: int) -> str:
    return _FieldProto.Type.Name(value)


def _label_name(value: int) -> str:
    return _FieldProto.Label.Name(value)


def _walk_messages(prefix: str, message: descriptor_pb2.DescriptorProto, out: dict) -> None:
    """Record `message` and recurse into nested types under `prefix`."""
    full_name = f"{prefix}.{message.name}"
    out[full_name] = {
        str(f.number): {
            "name": f.name,
            "type": _type_name(f.type),
            "label": _label_name(f.label),
            "type_name": f.type_name,  # for message/enum fields, e.g. ".market.v1.Source"
        }
        for f in message.field
    }
    for nested in message.nested_type:
        _walk_messages(full_name, nested, out)


def extract_schema() -> dict:
    """Compile the protos to a descriptor set and reduce it to locked facts."""
    protos = sorted(str(p) for p in PROTO_DIR.glob("*.proto"))
    if not protos:
        sys.exit("FAIL: no .proto files under contracts/proto")

    with tempfile.NamedTemporaryFile(suffix=".pb") as tmp:
        subprocess.run(
            ["protoc", f"--proto_path={PROTO_DIR}", f"--descriptor_set_out={tmp.name}", *protos],
            check=True,
        )
        fds = descriptor_pb2.FileDescriptorSet()
        fds.ParseFromString(Path(tmp.name).read_bytes())

    messages: dict = {}
    enums: dict = {}
    for file in fds.file:
        prefix = file.package
        for message in file.message_type:
            _walk_messages(prefix, message, messages)
        for enum in file.enum_type:
            enums[f"{prefix}.{enum.name}"] = {str(v.number): v.name for v in enum.value}

    return {"messages": messages, "enums": enums}


def diff_additive(locked: dict, current: dict) -> list[str]:
    """Return breaking (non-additive) changes; empty list means additive-only."""
    problems: list[str] = []

    for msg_name, fields in locked.get("messages", {}).items():
        cur_fields = current.get("messages", {}).get(msg_name)
        if cur_fields is None:
            problems.append(f"message {msg_name} was removed")
            continue
        for number, locked_field in fields.items():
            cur_field = cur_fields.get(number)
            if cur_field is None:
                problems.append(f"{msg_name} field #{number} ({locked_field['name']}) was removed")
            elif cur_field != locked_field:
                problems.append(
                    f"{msg_name} field #{number} changed: {locked_field} -> {cur_field}"
                )

    for enum_name, values in locked.get("enums", {}).items():
        cur_values = current.get("enums", {}).get(enum_name)
        if cur_values is None:
            problems.append(f"enum {enum_name} was removed")
            continue
        for number, locked_name in values.items():
            cur_name = cur_values.get(number)
            if cur_name is None:
                problems.append(f"{enum_name} value #{number} ({locked_name}) was removed")
            elif cur_name != locked_name:
                problems.append(
                    f"{enum_name} value #{number} renamed: {locked_name} -> {cur_name}"
                )

    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--update",
        action="store_true",
        help="rewrite the lock (only when deliberately minting a new version)",
    )
    args = parser.parse_args()

    current = extract_schema()

    if args.update:
        LOCK_PATH.write_text(json.dumps(current, indent=2, sort_keys=True) + "\n")
        print(f"ok: wrote {LOCK_PATH.relative_to(ROOT)}")
        return 0

    if not LOCK_PATH.exists():
        sys.exit(
            f"FAIL: {LOCK_PATH.relative_to(ROOT)} missing — run "
            "`python3 scripts/check_proto_additive.py --update` to create it"
        )

    locked = json.loads(LOCK_PATH.read_text())
    problems = diff_additive(locked, current)
    if problems:
        print("FAIL: non-additive proto changes within a version:")
        for problem in problems:
            print(f"  - {problem}")
        print(
            "\nWithin a version, schema changes must be additive. Mint a new "
            "version (e.g. market.v2) for a breaking change. If you deliberately "
            "did so, run `python3 scripts/check_proto_additive.py --update`."
        )
        return 1

    msg_count = len(current["messages"])
    enum_count = len(current["enums"])
    print(f"ok: proto schema is additive-only ({msg_count} messages, {enum_count} enums locked)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
