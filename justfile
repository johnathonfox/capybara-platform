default: test

# full local stack: k3d cluster + tilt (needs k3d, kubectl, tilt)
dev:
    ./deploy/k3d/bootstrap.sh
    tilt up

# tear the local stack down
down:
    -tilt down
    -k3d cluster delete capybara

test:
    cargo test --workspace

lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings

contracts:
    python3 scripts/validate_contracts.py
    python3 scripts/check_proto_additive.py

# refresh the proto schema lock — only when deliberately minting a new version
proto-lock:
    python3 scripts/check_proto_additive.py --update

# build a release image for one service, e.g. `just image gateway`
image service:
    docker build --build-arg SERVICE={{service}} -t capybara/{{service}}:dev .

# play a capture NDJSON onto the local bus (REPLAY_SPEED/KAFKA_BROKERS env optional)
replay capture:
    REPLAY_PATH={{capture}} cargo run -p replay
