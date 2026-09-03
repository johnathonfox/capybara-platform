#!/usr/bin/env bash
# Build the workspace, wrap each service binary in an image, import those images
# into the local k3s containerd, and apply the devbox overlay pinned to them.
#
# Runs ON the devbox host, which is also the GitHub Actions runner — that
# colocation is the whole point. Because the builder and the cluster share a
# machine, images move via `ctr images import` and no registry, pull secret, or
# registry auth exists anywhere in this path.
#
# Usage: deploy-devbox.sh <image-tag>       (the tag is normally the git SHA)
set -euo pipefail

TAG="${1:?usage: deploy-devbox.sh <image-tag>}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

export KUBECONFIG="${KUBECONFIG:-/etc/rancher/k3s/k3s.yaml}"

# Every service in deploy/k8s/base that runs one of our binaries. web-ui is
# absent deliberately: it needs the dx/wasm/npm toolchain and builds from its
# own Dockerfile, so it is handled separately below.
SERVICES=(feed-handlers consolidator core-api gateway bot-runtime agent-runner
          mcp-server strategy-controller scanner)

echo "::group::cargo build --release (one build, all services)"
# ONE build for the whole workspace. The runner's target/ persists between runs,
# so this is incremental after the first deploy. Building per-service through
# the project Dockerfile instead would be ~10 minutes EACH with no shared cache.
cargo build --release "${SERVICES[@]/#/-p}"
echo "::endgroup::"

STAGE="$(mktemp -d)"
restore() {
  # Put the overlay back however we exit; a half-edited kustomization.yaml
  # would silently pin the NEXT deploy to this run's tag.
  [ -f "$STAGE/kustomization.yaml.orig" ] \
    && cp "$STAGE/kustomization.yaml.orig" \
         "$REPO_ROOT/deploy/k8s/overlays/devbox/kustomization.yaml"
  rm -rf "$STAGE"
}
trap restore EXIT

for svc in "${SERVICES[@]}"; do
  echo "::group::image capybara/${svc}:${TAG}"
  cp "target/release/${svc}" "$STAGE/${svc}"
  # `--build-arg SERVICE` selects which binary the Containerfile copies; the
  # build context is the staging dir so the whole repo is not sent.
  podman build -q -f deploy/runners/Containerfile.thin \
      --build-arg "SERVICE=${svc}" \
      -t "capybara/${svc}:${TAG}" "$STAGE" > /dev/null
  # Import into k3s's containerd. `podman save` writes a docker-archive that
  # `ctr images import` understands.
  podman save "capybara/${svc}:${TAG}" | sudo -n k3s ctr images import - > /dev/null
  echo "::endgroup::"
done

echo "::group::image capybara/web-ui:${TAG}"
# web-ui builds from its own Dockerfile: it needs dx, wasm and npm, which the
# thin path deliberately does not carry.
podman build -q -f services/web-ui/Dockerfile -t "capybara/web-ui:${TAG}" . > /dev/null
podman save "capybara/web-ui:${TAG}" | sudo -n k3s ctr images import - > /dev/null
echo "::endgroup::"

echo "::group::apply overlay"
# Pin every image to THIS build's tag. Never the mutable `:dev` tag: with
# `imagePullPolicy: IfNotPresent`, a rebuilt `:dev` makes the node reuse its
# cached layer, and `kubectl rollout status` then reports success while the pod
# runs the previous binary. That has happened here before. A unique tag per
# build is what makes the rollout mean something.
KUSTOMIZATION="deploy/k8s/overlays/devbox/kustomization.yaml"
cp "$KUSTOMIZATION" "$STAGE/kustomization.yaml.orig"

# Append the `images:` block as plain YAML rather than shelling out to
# `kustomize edit set image`. The standalone `kustomize` binary is NOT installed
# on this host (only `kubectl`, which embeds kustomize for `apply -k` but
# exposes no `edit` subcommand), and adding a tool just to rewrite four lines of
# YAML is a dependency for nothing.
{
  echo ""
  echo "images:"
  for svc in "${SERVICES[@]}" web-ui; do
    echo "  - name: capybara/${svc}"
    echo "    newTag: ${TAG}"
  done
} >> "$KUSTOMIZATION"

kubectl apply -k deploy/k8s/overlays/devbox

# Restore the overlay: the tag belongs to this run, not to the tree. Runs even
# on failure via the EXIT trap below, so a failed apply cannot leave a dirty
# checkout behind for the next run to build on.
cp "$STAGE/kustomization.yaml.orig" "$KUSTOMIZATION"
echo "::endgroup::"
