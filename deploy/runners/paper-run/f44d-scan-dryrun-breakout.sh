# paper-run-image: idea-scout
# paper-run-secrets: MASSIVE_API_KEY FINNHUB_API_KEY IDEA_ALPACA_KEY_ID IDEA_ALPACA_SECRET_KEY
# paper-run-deadline: 1500
# F-44 D slice 4: the operator's choice (2026-10-24: "option 2, breakout setups
# only") first replayed at the deployed defaults (IDEA_SWING_SHORTLIST 500,
# IDEA_SWING_MAX_PER_SETUP 3 per family, from the registered loosening) with
# IDEA_SWING_SETUPS=base_break,base_breakdown, the breakout family only. The
# same sessions, populations and criteria as f44d-scan-dryrun.sh; G0 is
# unchanged by a swing knob and was overridden by the operator. Reported, not
# gated. One family armed caps a scan at 3, so G3's yield clause cannot pass;
# the go-live setting (5 per family) is f44d-scan-dryrun-breakout5. Read-only:
# no core-api token, no database, no order.
set -eu
start=$(date +%s)
STORED="2026-10-02:AMOD 2026-10-02:APUS 2026-10-02:CTVA 2026-10-02:NAUT 2026-10-02:PCVX 2026-10-02:PTC
2026-10-02:SDEV 2026-10-02:SSM 2026-10-02:VEEA 2026-10-02:XP 2026-10-05:EWZ 2026-10-05:PAGS 2026-10-05:PSKY
2026-10-05:SDEV 2026-10-05:STNE 2026-10-06:AIXI 2026-10-06:AMOD 2026-10-06:IPDN 2026-10-06:JAGX
2026-10-06:NXH 2026-10-06:OPCH 2026-10-06:SXTC 2026-10-06:VCIG 2026-10-07:AIXI 2026-10-07:BSP 2026-10-07:DKI
2026-10-07:LPCN 2026-10-07:XRPN 2026-10-08:AAOI 2026-10-08:CMG 2026-10-08:PCRX 2026-10-08:SAIQ 2026-10-08:SDEV
2026-10-09:CCI 2026-10-09:NAUT 2026-10-09:VZ 2026-10-09:WFF 2026-10-09:ZENA 2026-10-12:BMBL 2026-10-12:CTNM
2026-10-12:FIGS 2026-10-12:SVC 2026-10-12:YMAT 2026-10-13:BKYI 2026-10-13:BMBL 2026-10-13:FUN 2026-10-13:TCRT
2026-10-13:YFOR 2026-10-14:BSP 2026-10-14:GLND 2026-10-14:LQDA 2026-10-14:SKYD 2026-10-14:TCRT 2026-10-15:AMOD
2026-10-15:CRWV 2026-10-15:ERIC 2026-10-15:RKLB 2026-10-15:UWMC 2026-10-16:CRWV 2026-10-16:PLUG 2026-10-16:SOXL
2026-10-16:TCRT 2026-10-16:XLAB 2026-10-19:ANNX 2026-10-19:CANG 2026-10-19:CLF 2026-10-19:SLN 2026-10-19:WORX
2026-10-20:FISN 2026-10-20:GM 2026-10-20:SAIQ 2026-10-20:SE 2026-10-20:XPEV 2026-10-21:AMOD 2026-10-21:AVEX
2026-10-21:CYPH 2026-10-21:NFLX 2026-10-21:PDSB 2026-10-22:FPS 2026-10-22:JBLU 2026-10-22:NCPL 2026-10-22:NOK"
NAMED="CTVA AMTD CAPS FRGT GP INNI OBAI SDEV VEEA NXL SLN PTC OPCH PCRX BMBL"
set --
for p in $STORED; do set -- "$@" --explain "$p"; done
for s in $NAMED; do set -- "$@" --explain "*:$s"; done
RUST_LOG=warn IDEA_SWING_SETUPS=base_break,base_breakdown idea_scan_dryrun run --from 2026-10-02 --to 2026-10-23 --twice "$@"
echo "RESULT read-only; nothing was sent ($(( $(date +%s) - start )) s)"
