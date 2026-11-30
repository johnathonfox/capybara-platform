#!/usr/bin/env bash
# Apply the devbox overlay, pinned to one commit's images in the registry.
#
# This script BUILDS NOTHING. The `images` CI job builds each service once and
# pushes it to ghcr.io; every environment then pulls that same artifact. An
# earlier version of this script built images locally on the devbox host and
# imported them into k3s with `ctr images import`, which failed for two reasons
# worth remembering:
#
#   1. `podman save` stamps a `localhost/` prefix on the image name, so
#      containerd held `localhost/capybara/core-api:<sha>` while the manifest
#      asked for `capybara/core-api:<sha>`. The kubelet resolved the bare name
#      to docker.io, tried to pull, and every pod sat in ImagePullBackOff.
#      A fully-qualified ghcr.io reference has nothing to disambiguate.
#   2. Building on the Fedora host meant the runtime image had to be Fedora too
#      (bookworm's older glibc cannot exec those binaries) -- so the devbox ran
#      a DIFFERENT artifact from the same commit than k3d or prod would.
#
# Usage: deploy-devbox.sh <image-tag> <registry-prefix>
#   e.g. deploy-devbox.sh 2700447 ghcr.io/johnathonfox
set -euo pipefail

TAG="${1:?usage: deploy-devbox.sh <image-tag> <registry-prefix>}"
REGISTRY="${2:?usage: deploy-devbox.sh <image-tag> <registry-prefix>}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

export KUBECONFIG="${KUBECONFIG:-/etc/rancher/k3s/k3s.yaml}"

SERVICES=(feed-handlers consolidator core-api gateway bot-runtime agent-runner
          mcp-server strategy-controller scanner idea-scout index-watch bank-sync telegram-bot web-ui)

KUSTOMIZATION="deploy/k8s/overlays/devbox/kustomization.yaml"
BACKUP="$(mktemp)"
cp "$KUSTOMIZATION" "$BACKUP"
restore() {
  # Put the overlay back however we exit; a half-edited kustomization.yaml would
  # silently pin the NEXT deploy to this run's tag.
  cp "$BACKUP" "$KUSTOMIZATION"
  rm -f "$BACKUP"
}
trap restore EXIT

# Rewrite each `capybara/<svc>` reference to this commit's registry image.
#
# Appended as plain YAML rather than via `kustomize edit set image`: the
# standalone `kustomize` binary is not installed on this host (only `kubectl`,
# which embeds kustomize for `apply -k` but exposes no `edit` subcommand), and
# adding a tool to rewrite a few lines of YAML is a dependency for nothing.
#
# The tag is the commit SHA and never a mutable tag like `:dev`. With
# `imagePullPolicy: IfNotPresent`, a rebuilt `:dev` lets the node reuse its
# cached layer while `kubectl rollout status` reports success -- a green deploy
# running the previous binary. That has happened in this repo before.
{
  echo ""
  echo "images:"
  for svc in "${SERVICES[@]}"; do
    echo "  - name: capybara/${svc}"
    echo "    newName: ${REGISTRY}/capybara-${svc}"
    echo "    newTag: ${TAG}"
  done
} >> "$KUSTOMIZATION"

kubectl apply -k deploy/k8s/overlays/devbox
