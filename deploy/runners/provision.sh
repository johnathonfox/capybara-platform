#!/usr/bin/env bash
# Provision a self-hosted GitHub Actions runner host (Fedora) for this repo.
#
# Run ON the host, as the user the runner executes as, with passwordless sudo:
#
#   ./provision.sh                 # packages + container runtime
#   ./provision.sh --grow-disk     # also extend the root LV to fill the VG
#   ./provision.sh --with-k3s      # also install k3s (BOTH bare hosts need it)
#
# This provisions the HOST, not the runner agent. Install the runner itself
# under /opt/actions-runner, never in $HOME: SELinux will not let systemd
# execute a unit's ExecStart out of a home directory (`init_t` denied execute
# on `user_home_t`), so `svc.sh install` produces a service that fails
# 203/EXEC. Both hosts were originally extracted into ~ and neither had a
# service at all until 2026-09-07 -- they were being started by hand, so a
# transient network blip took CI down until someone noticed.
#
# Idempotent: safe to re-run.
#
# WHY THIS FILE EXISTS
# --------------------
# On 2026-09-03 the `integration` job had never once run to completion on
# capybara-paper. Not flaky -- never. Four separate gaps were stacked behind
# each other, and each was invisible until the one in front of it was fixed, so
# they were found one CI round-trip at a time. Every one is handled below. A
# rebuilt runner should cost one command, not that afternoon again.
set -euo pipefail

GROW_DISK=0
WITH_K3S=0
for arg in "$@"; do
  case "$arg" in
    --grow-disk) GROW_DISK=1 ;;
    --with-k3s)  WITH_K3S=1 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

sudo -n true 2>/dev/null || { echo "need passwordless sudo" >&2; exit 1; }

# --- 1. Container runtime -----------------------------------------------------
#
# GitHub Actions implements a job's `services:` block by shelling out to a
# binary literally named `docker`. Fedora ships podman and no docker, so the
# integration job died at "docker: command not found" before it compiled a line.
# `podman-docker` supplies /usr/bin/docker as a shim over podman.
echo "==> container runtime"
sudo -n dnf install -y podman podman-docker

# Actions service containers are addressed by SHORT names (`postgres:16`).
# Fedora ships three unqualified-search-registries with
# `short-name-mode = "enforcing"`, which makes podman PROMPT for which registry
# to use -- and a CI runner has no TTY, so the pull fails with "short-name
# resolution enforced but cannot prompt without a TTY". Pin docker.io and make
# resolution permissive.
sudo -n tee /etc/containers/registries.conf.d/99-github-runner.conf > /dev/null <<'CONF'
unqualified-search-registries = ["docker.io"]
short-name-mode = "permissive"
CONF
sudo -n touch /etc/containers/nodocker   # silences the shim's banner on every call

# The runner talks to podman over its user socket. `enable-linger` is required,
# not optional: without it the user's systemd instance is torn down when no
# login session exists, taking the socket with it, and the next job after a
# reboot fails in a way that looks nothing like this cause.
echo "==> rootless podman socket"
systemctl --user enable --now podman.socket
loginctl enable-linger "$USER"

# --- 2. Build + test tooling --------------------------------------------------
#
# `psql` is used by the integration job's "wait for services to actually accept
# queries" step. GitHub-hosted ubuntu-latest preinstalls it; Fedora does not, so
# the wait loop failed 60 times and reported "never accepted a query" -- which
# reads as a broken database rather than a missing client.
#
# The compiler set mirrors the project Dockerfile's Debian package list, without
# which cargo fails at "linker `cc` not found".
echo "==> build and test tooling"
sudo -n dnf install -y \
  postgresql \
  gcc gcc-c++ make cmake pkgconf-pkg-config protobuf-compiler \
  libcurl-devel openssl-devel cyrus-sasl-devel zlib-ng-compat-devel libzstd-devel

# --- 3. Disk ------------------------------------------------------------------
#
# The Fedora installer gave root a 15G logical volume and left the rest of the
# volume group unallocated -- 111G of 126G on both hosts. A single CI run
# (cargo target/ + container images) consumed 5.4G of the 12G free, so this is
# a near-term wall, not a theoretical one.
#
# Opt-in because XFS grows online but CANNOT be shrunk: this is one-way.
if [ "$GROW_DISK" = "1" ]; then
  echo "==> extending root to fill the volume group (irreversible)"
  sudo -n lvextend -l +100%FREE /dev/fedora/root || true   # no-op if already full
  sudo -n xfs_growfs /
  df -h /
fi

# --- 4. k3s (BOTH bare hosts) -------------------------------------------------
#
# This used to say "deploy targets only", which was wrong and cost an afternoon
# on 2026-09-07. `capybara-paper` needs k3s because `deploy-devbox` deploys to
# it. `capybara-live` needs it too and is NOT a deploy target: the
# `live-readiness` job asserts `k3s kubectl get nodes` reports Ready, so
# provisioning that host without this flag produces a runner that comes online
# and then fails the only job that targets it.
#
# `--write-kubeconfig-mode 644` lets the runner user use kubectl without sudo,
# which the deploy job relies on.
if [ "$WITH_K3S" = "1" ]; then
  echo "==> k3s"
  if ! command -v k3s > /dev/null; then
    curl -sfL https://get.k3s.io | sudo -n sh -s - --write-kubeconfig-mode 644
  fi
  sudo -n systemctl enable --now k3s
  # Wait for the node to REGISTER before waiting for it to be Ready. `kubectl
  # wait --all` against an empty node list does not block -- it exits non-zero
  # with "no matching resources found", which under `set -e` fails the whole
  # provision even though k3s is starting normally. Measured on a fresh install
  # 2026-09-07: the wait errored immediately, the node appeared moments later,
  # and was Ready within 10s. So poll for existence, then wait on the condition.
  echo "==> waiting for the k3s node to register"
  for _ in $(seq 1 60); do
    if KUBECONFIG=/etc/rancher/k3s/k3s.yaml kubectl get nodes \
        --no-headers 2> /dev/null | grep -q .; then
      break
    fi
    sleep 2
  done
  KUBECONFIG=/etc/rancher/k3s/k3s.yaml kubectl wait --for=condition=Ready node --all --timeout=120s
fi

# --- 5. Verify ----------------------------------------------------------------
#
# Presence checks are not proof, so the container runtime is exercised for real:
# a short-name pull is exactly what failed here, twice, for two different
# reasons.
echo "==> verifying"
fail=0
for b in docker podman psql cc g++ make cmake pkg-config protoc; do
  command -v "$b" > /dev/null || { echo "  MISSING: $b"; fail=1; }
done
systemctl --user is-active --quiet podman.socket || { echo "  podman.socket inactive"; fail=1; }
[ "$(loginctl show-user "$USER" --property=Linger --value)" = "yes" ] || { echo "  linger not enabled"; fail=1; }
docker pull -q postgres:16 < /dev/null > /dev/null 2>&1 || { echo "  short-name pull FAILED"; fail=1; }
[ "$fail" = "0" ] && echo "  all checks passed" || { echo "  provisioning incomplete"; exit 1; }
