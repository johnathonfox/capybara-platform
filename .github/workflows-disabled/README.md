# GitHub Actions: disabled

These workflows were moved out of `.github/workflows/` on 2026-10-18 so that
GitHub Actions no longer runs them. GitHub only picks up workflow files under
`.github/workflows/`, so nothing here triggers on push, pull_request or
workflow_dispatch.

They are kept, unchanged, as the reference for the migration to the
self-hosted GitLab instance (`.gitlab-ci.yml`). Once that pipeline covers
the same gates (`rust`, `contracts`, `integration`, `images`, the devbox
deploy and `paper-run`), delete this directory.

To re-enable a workflow on GitHub, move it back:

    git mv .github/workflows-disabled/ci.yml .github/workflows/ci.yml

Note that the self-hosted runners (`capybara-paper`, `capybara-live`) stay
registered with the repository until they are removed under
Settings → Actions → Runners, and the `GHCR_PULL_TOKEN` secret, the
`capybara-paper` / `capybara-live` environments and the
`DEVBOX_DEPLOY_PAUSED` variable stay in the repository settings.
