# `tools/promote` no longer takes the service token on argv (#99) — verified 2026-09-16

`--token <bearer>` was the only way to hand `promote --submit` its registry
bearer. That bearer is `BOT_SERVICE_TOKEN`, admitted by core-api as role
`service` (it can place orders and close positions), and argv is readable by
every local user in `/proc/<pid>/cmdline` and lands in shell history.

The flag is gone. `--submit` reads `BOT_SERVICE_TOKEN` from the environment,
the same variable `agent-runner`'s `factory_run --submit` already reads; unset
or empty is an error, never an unauthenticated POST.

Local, built binary (worktree target, not a shared one), against a Python
stand-in for the registry that records the `Authorization` header it receives:

| invocation | result |
|---|---|
| `promote … --submit --token argv-token` | exit 2, `error: unexpected argument '--token' found`; nothing POSTed |
| `env -u BOT_SERVICE_TOKEN promote … --submit` | exit 1, `--submit requires BOT_SERVICE_TOKEN to be set`; nothing POSTed |
| `BOT_SERVICE_TOKEN=env-token promote … --submit` | exit 0; stand-in recorded `/strategies/promote-golden/versions/1/promotion auth=Bearer env-token` |

Unit (both failed against a stub before the fix):
`the_service_token_is_not_accepted_on_the_command_line`,
`submit_reads_the_token_from_the_environment`, and
`submit_without_a_token_in_the_environment_is_an_error`.

No broker or account state is involved; nothing was deployed.
