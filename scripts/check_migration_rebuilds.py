#!/usr/bin/env python3
"""Fail if a crate embeds sqlx migrations without telling cargo to rebuild it
when they change.

`sqlx::migrate!("DIR")` reads DIR at compile time, and on stable Rust cargo
does not track that read: adding a migration file does not recompile the crate.
A build that keeps its target dir (the paper host's image build does, through
a BuildKit cache mount) then ships the OLD embedded set. On 2026-10-17 that is
how the consolidator came up on the #226 commit, said "migrations applied",
and never created `universe_facts`: its binary predated 0006. The first
universe-facts run failed on the missing table after an hour of vendor calls.

Every crate that calls `sqlx::migrate!("DIR")` must have a build.rs printing
`cargo:rerun-if-changed=DIR`, with DIR the same directory relative to the
crate. A build/validation script, not a service -- the same standing as
scripts/validate_contracts.py.
"""
import os
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
MIGRATE = re.compile(r'sqlx::migrate!\(\s*"([^"]+)"\s*\)')
RERUN = re.compile(r"cargo:rerun-if-changed=([^\"\\\s]+)")
SKIP_DIRS = {"target", ".git", "node_modules"}


def crate_root(path, root):
    """The nearest directory at or above `path` holding a Cargo.toml."""
    d = path.parent
    while True:
        if (d / "Cargo.toml").exists():
            return d
        if d == root or d.parent == d:
            return None
        d = d.parent


def rust_files(root):
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for f in filenames:
            if f.endswith(".rs") and f != "build.rs":
                yield pathlib.Path(dirpath) / f


def problems(root):
    out = []
    for rs in sorted(rust_files(root)):
        text = rs.read_text(encoding="utf-8", errors="replace")
        for m in MIGRATE.finditer(text):
            rel = rs.relative_to(root)
            crate = crate_root(rs, root)
            if crate is None:
                out.append(f"{rel}: migrate!(\"{m.group(1)}\") outside any crate")
                continue
            want = os.path.normpath(crate / m.group(1))
            build = crate / "build.rs"
            if not build.exists():
                out.append(
                    f"{rel}: migrate!(\"{m.group(1)}\") but {crate.relative_to(root)} has no "
                    f"build.rs printing cargo:rerun-if-changed={m.group(1)}"
                )
                continue
            tracked = {
                os.path.normpath(crate / p)
                for p in RERUN.findall(build.read_text(encoding="utf-8"))
            }
            if want not in tracked:
                out.append(
                    f"{rel}: migrate!(\"{m.group(1)}\") but {build.relative_to(root)} does not "
                    f"print cargo:rerun-if-changed={m.group(1)}"
                )
    return out


def main():
    found = problems(ROOT)
    for p in found:
        print(f"::error::{p}")
    if found:
        print(f"{len(found)} sqlx::migrate! caller(s) would not rebuild on a new migration")
        return 1
    print("every sqlx::migrate! caller rebuilds when its migrations change")
    return 0


if __name__ == "__main__":
    sys.exit(main())
