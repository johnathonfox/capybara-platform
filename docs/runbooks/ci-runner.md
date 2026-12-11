# The CI VM (`capybara-ci`): build, register, switch on

CI's three test jobs (`rust`, `contracts`, `integration`) run on GitHub's
hosted runners unless the repo variable `CI_RUNNER` is `self-hosted`. Then
they run on a dedicated CI VM on the operator's VM host, with warm caches
and no paid minutes (DECISIONS 47). Images and deploys stay where they are
(`images-host`, `deploy-devbox` on `capybara-paper`).

**The rule that makes this safe:** the CI VM runs pull-request code, so it
holds nothing worth stealing and can reach nothing worth breaking.
- It is a **separate VM**, never `capybara-paper` or `capybara-live`, and
  never a second runner on either (#115).
- **No secret** is ever put on it: no repository or environment secret, no
  broker key, no kubeconfig, no SSH key to another host.
- **The runner's user has no sudo.** It is in the `docker` group, which is
  root on this VM. That is acceptable only because the VM holds nothing.
- **No route to the paper or live host.** Block it on the VM host's
  firewall, not only on the VM.
- **Unchanged repo settings still matter:**
  - Workflows do not run for fork pull requests
    (`run_workflows_from_fork_pull_requests: false`).
  - Only collaborators with write access can open a same-repo PR.

## The VM

| | |
|---|---|
| OS | Fedora Server, the same release as `capybara-paper`, x86_64 |
| CPU | 8 vCPU (a workspace build is the bottleneck; more helps linearly up to ~16) |
| Memory | 16 GB minimum, 24 GB comfortable (clippy, tests and the WASM build each hold the whole workspace's metadata; two runners at once) |
| Disk | 150 GB, one filesystem. Each runner keeps two cargo build directories (`rust`, `integration`) of roughly 10–20 GB each with debuginfo off, plus the container images for Postgres, Timescale and Redis |
| Network | Outbound HTTPS only: github.com and its asset hosts, crates.io and static.crates.io, static.rust-lang.org, pypi.org and files.pythonhosted.org, mirror.gcr.io. No inbound. No route to `capybara-paper` or `capybara-live` |
| Hostname | `capybara-ci` |

Two runners on the VM, so `rust` and `integration` run side by side:

| Runner | Labels | Runs |
|---|---|---|
| `capybara-ci-1` | `self-hosted`, `capybara-ci`, `capybara-ci-db` | any job, including `integration` |
| `capybara-ci-2` | `self-hosted`, `capybara-ci` | `rust`, `contracts` |

Only one runner carries `capybara-ci-db`. `integration`'s service
containers bind fixed host ports (5432, 5433, 6379), so two at once on one
VM would collide.

## 1. Packages (as root)

```
dnf -y upgrade
dnf -y install git gcc gcc-c++ make cmake clang perl pkgconf-pkg-config \
  protobuf-compiler protobuf-devel openssl-devel cyrus-sasl-devel libzstd-devel \
  zlib-ng-compat-devel libcurl-devel postgresql python3 python3-pip jq tar \
  unzip kubernetes-client libicu lttng-ust
```

What each group is for:
- `protobuf-compiler`: `prost-build` compiles `contracts/proto`.
- `openssl`, `sasl`, `zstd`, `zlib`, `curl` and `cmake`: `rdkafka`'s native
  build.
- `postgresql`: the client. `integration` waits on `psql`.
- `kubernetes-client`: `kubectl kustomize` for `contracts`' overlay checks.
  It never talks to a cluster.
- `libicu` and `lttng-ust`: the Actions runner itself.

**Docker** (`integration`'s `services:` need the Docker daemon and CLI;
podman's docker shim is not supported for service containers):

```
dnf -y install dnf-plugins-core
dnf config-manager addrepo --from-repofile=https://download.docker.com/linux/fedora/docker-ce.repo
dnf -y install docker-ce docker-ce-cli containerd.io
systemctl enable --now docker
```

## 2. The runner user (as root)

```
useradd --create-home --shell /bin/bash ci
usermod -aG docker ci
```

No `wheel` group, no sudoers entry. CI's steps that call `sudo` (the hosted
runner's disk reclaim and `apt-get`) are skipped on a self-hosted runner.

## 3. Rust (as `ci`)

```
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
. ~/.cargo/env
rustup component add rustfmt clippy
rustup target add wasm32-unknown-unknown
```

CI's `dtolnay/rust-toolchain@stable` step keeps the toolchain current.

## 4. The two runners

Runner software goes under `/opt` (not `~`), so systemd can execute it under
SELinux in enforcing mode.

Get a registration token: in the repo, Settings → Actions → Runners → New
self-hosted runner (Linux, x64). It is valid for an hour. The page also shows
the current runner version and its download line; use those.

As root:

```
for n in 1 2; do
  install -d -o ci -g ci /opt/actions-runner-$n
done
```

As `ci`, for each runner (labels from the table above):

```
cd /opt/actions-runner-1
curl -o runner.tar.gz -L <the download URL from the page>
tar xzf runner.tar.gz
./config.sh --url https://github.com/johnathonfox/capybara-platform \
  --token <registration token> --name capybara-ci-1 \
  --labels capybara-ci,capybara-ci-db --work _work --unattended
```

Runner 2 is the same, with `/opt/actions-runner-2`, `--name capybara-ci-2`
and `--labels capybara-ci`.

As root, install each as a service running as `ci`:

```
cd /opt/actions-runner-1 && ./svc.sh install ci && ./svc.sh start
cd /opt/actions-runner-2 && ./svc.sh install ci && ./svc.sh start
```

If SELinux still blocks the service (`ausearch -m avc -ts recent`), relabel
the runner directories: `restorecon -Rv /opt/actions-runner-*`.

Both runners should show **Idle** under Settings → Actions → Runners.

## 5. Housekeeping

The build directories live in `~ci/.cache/capybara-ci/<runner>/`, outside
the checkout (which `actions/checkout` cleans on every run). They only grow.
As root, a weekly timer:

`/etc/systemd/system/ci-prune.service`
```
[Unit]
Description=Prune the CI VM's build caches when the disk is over 75%

[Service]
Type=oneshot
ExecStart=/bin/sh -c 'docker system prune -af --filter until=168h; \
  use=$(df --output=pcent / | tail -1 | tr -dc 0-9); \
  [ "$use" -gt 75 ] && rm -rf /home/ci/.cache/capybara-ci/*; true'
```

`/etc/systemd/system/ci-prune.timer`
```
[Timer]
OnCalendar=Sun 06:00
Persistent=true

[Install]
WantedBy=timers.target
```

```
systemctl daemon-reload && systemctl enable --now ci-prune.timer
```

**Clearing the caches costs time, not correctness.** The next build is cold:
about the hosted runner's time.

**Updates:** `dnf-automatic` with automatic reboots is fine. A job cut off by
a reboot fails and is re-run; a damaged build directory is fixed by deleting
it.

## 6. Switch CI onto it

With both runners Idle, set the switch:

```
gh variable set CI_RUNNER --body self-hosted
```

The next push or PR runs `rust`, `contracts` and `integration` on the VM. The
first run is cold; compare the second run's job times with the hosted ones.

**Switch back** (VM down, or anything odd):

```
gh variable delete CI_RUNNER
```

The jobs return to GitHub's runners on the next run. Nothing else changes.

## What stays on GitHub's runners or on `capybara-paper`

- **`images`** is skipped while `IMAGE_BUILDER` is `paper-host`.
- **`images-host` and `deploy-devbox`** run on `capybara-paper`, push-only,
  as before.
- **`live-readiness`** is dispatch-only, on `capybara-live`.
- **`paper-run` and `devbox-diagnostics`** run on `capybara-paper`, as
  before.
