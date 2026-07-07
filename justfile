default: test

# phase 0 wires k3d + tilt (PLAN.md)
dev:
    @echo "phase 0: k3d cluster + tilt up — see PLAN.md"

test:
    cargo test --workspace

lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings

contracts:
    python3 scripts/validate_contracts.py

# phase 1 wires tools/replay (PLAN.md)
replay capture:
    @echo "phase 1: replay {{capture}} onto the local bus — see PLAN.md"
