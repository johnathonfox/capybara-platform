# W2 follow-up: why the ideas and briefs workers report a core-api step
# error, and why "up" was sent twice. Read-only.
# paper-run-deadline: 30
# paper-run-logs: telegram-bot agent-runner
NEEDS_OPEN=0
core GET "/watch/board"
expect 200 "core-api up"
