# W2 on the paper host: telegram-bot armed. Read-only: its logs show whether
# it polls, who it answered, and any errors.
# paper-run-deadline: 30
# paper-run-logs: telegram-bot
NEEDS_OPEN=0
core GET "/watch/board"
expect 200 "core-api up"
