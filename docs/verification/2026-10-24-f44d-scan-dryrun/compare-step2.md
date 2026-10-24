## Verdict

| Criterion | Result | Detail |
|---|---|---|
| Population | as registered | 12 sessions, 70 rows, 68 pairs (pre-registered 12, 70, 68) |
| G0 faithfulness | FAIL | 2 of 12 census sessions reproduced (needs >= 10) |
| G1 structural | PASS | 0 violations over 80 candidates in 16 sessions; --twice: identical, no pass-2 read outside pass 1's |
| G2 exclusion recall | PASS | corporate action 100% PASS; not shortable (as a short) 100% PASS; illiquid / penny / frenzy 100% PASS; extended / chasing 100% PASS |
| G3 pool | PASS | 5 of 5 metrics (needs >= 4); yield PASS |
| If Alpaca had listed them by the scan morning | reported | never gated: 2 swing candidates named by 2 actions listed ahead; removed, G1's corporate-action clause 0 violations, G3 PASS, yield PASS |
| G4 hindsight | reported | never gated |

**Go-live allowed: no** (only when G0 to G3 pass on the pre-registered population).

## The run

Sessions 2026-10-02 to 2026-10-23: 16 scanned in 360.7 s; peak RSS 108892 kB; vendor calls 1105 (Massive 23, Alpaca 1050, Finnhub 16, Redis 16).
Today's inputs, not each session's: asset list today, universe facts today, earnings calendar today, 14398 assets listed.

Config:

```json
{
  "IDEA_BARS_LOOKBACK": 80,
  "IDEA_EARNINGS_BLACKOUT_DAYS": 2,
  "IDEA_EARNINGS_LOOKAHEAD_DAYS": 14,
  "IDEA_MAX_SPREAD_BPS": "50",
  "IDEA_MIN_AVG_VOLUME_20D": "500000",
  "IDEA_MIN_PRICE": "1",
  "IDEA_MOVER_BONUS": "1000",
  "IDEA_NEWS_DAYS_BACK": 7,
  "IDEA_NEWS_MIN_ARTICLES": 1,
  "IDEA_SCAN_AT_ET": "08:30",
  "IDEA_SCAN_FUNNEL": "movers",
  "IDEA_SCAN_MOVERS_TOP": 20,
  "IDEA_SCAN_SHORTLIST": 40,
  "IDEA_SCAN_TOP_N": 5,
  "IDEA_SWING_ASSET_CLASSES": "CS,ADRC,ETF",
  "IDEA_SWING_BENCHMARK": "SPY",
  "IDEA_SWING_CA_LOOKAHEAD_DAYS": 20,
  "IDEA_SWING_CA_LOOKBACK_DAYS": 30,
  "IDEA_SWING_EXCLUDED_CAP_TIERS": "nano,micro",
  "IDEA_SWING_EXCLUDE_SIC": "6770",
  "IDEA_SWING_HINT": "setup",
  "IDEA_SWING_LEVEL_MAX_DIST_PCT": "5",
  "IDEA_SWING_MAX_ABS_CHANGE_PCT": "12",
  "IDEA_SWING_MAX_ATR_PCT": "10",
  "IDEA_SWING_MAX_MOVE_ATR": "3",
  "IDEA_SWING_MAX_PER_SETUP": 3,
  "IDEA_SWING_MAX_RUN_20D_PCT": "50",
  "IDEA_SWING_MAX_VOLUME_RATIO_20": "5",
  "IDEA_SWING_MIN_AVG_VOLUME_20D": "1000000",
  "IDEA_SWING_MIN_DOLLAR_VOLUME": "20000000",
  "IDEA_SWING_MIN_GEOMETRY_RR": "1.5",
  "IDEA_SWING_MIN_PRICE": "5",
  "IDEA_SWING_MIN_STOP_ATR": "0.5",
  "IDEA_SWING_PIN_GAP_PCT": "15",
  "IDEA_SWING_PIN_MIN_SESSIONS": 3,
  "IDEA_SWING_PIN_RANGE_PCT": "1.5",
  "IDEA_SWING_SETUPS": "trend_pullback,rally_to_resistance,base_break,base_breakdown,climax_reversal,climax_top",
  "IDEA_SWING_SHORTLIST": 500,
  "dry_run.movers_walk_top_n": 15
}
```

## G0, faithfulness: FAIL (2 of 12 reproduced)

| Session | Stored set (post) | Replay top 5 | Replay walk | Verdict | Named differences | Fact mismatches | Re-scan posts |
|---|---|---|---|---|---|---|---|
| 2026-10-02 | AMOD SDEV CTVA NAUT SSM (10-05 12:30Z) | ZNB CYCU AMOD AIXI QTEX | ZNB CYCU AMOD AIXI QTEX XRPN SDEV FHTX IART WCT NXL APUS NNBR CTVA NAUT | MISS | ZNB spread_or_held; CYCU spread_or_held; AIXI spread_or_held; QTEX spread_or_held; XRPN spread_or_held; FHTX spread_or_held; IART spread_or_held; WCT spread_or_held; NXL spread_or_held; APUS spread_or_held; NNBR spread_or_held; SSM: ranked below 15 | - | 10-05 13:43Z: APUS PTC XP; 10-05 14:27Z: PCVX VEEA |
| 2026-10-05 | SDEV PSKY STNE EWZ PAGS (10-06 12:30Z) | MI SAIQ PTC QTEX VEEA | MI SAIQ PTC QTEX VEEA APUS SDEV PDSB WHLR SSM ALEC RXO PCVX XP STNE | MISS | MI spread_or_held; SAIQ spread_or_held; PTC spread_or_held; QTEX spread_or_held; VEEA spread_or_held; APUS spread_or_held; PDSB spread_or_held; WHLR spread_or_held; SSM spread_or_held; ALEC spread_or_held; RXO spread_or_held; PCVX spread_or_held; XP spread_or_held; PSKY: dropped (below_shortlist); EWZ: ranked below 15; PAGS: ranked below 15 | SDEV volume: 87541451.560963 vs 87541454.560963 (split or vendor revision); STNE volume: 29445306.257224 vs 29445304.81613 (split or vendor revision) | - |
| 2026-10-06 | VCIG SXTC OPCH AIXI JAGX (10-07 12:30Z) | XHG VCIG AVBP IPDN OLOX | XHG VCIG AVBP IPDN OLOX MOBX KAPA SXTC APUS MI VJET XRPN GCDT AMOD OPCH | MISS | XHG spread_or_held; AVBP spread_or_held; IPDN spread_or_held; OLOX spread_or_held; MOBX spread_or_held; KAPA spread_or_held; APUS spread_or_held; MI spread_or_held; VJET spread_or_held; XRPN spread_or_held; GCDT spread_or_held; AMOD spread_or_held; AIXI: ranked below 15; JAGX: ranked below 15 | - | 10-07 01:52Z: IPDN AMOD OPCH JAGX NXH |
| 2026-10-07 | LPCN DKI AIXI BSP XRPN (10-08 12:30Z) | PFAI LPCN NXTS LGCL SXTC | PFAI LPCN NXTS LGCL SXTC BIYA DKI FFR XRPN NCPL AIXI MTEN PENG HESM BULL | MISS | PFAI spread_or_held; NXTS spread_or_held; LGCL spread_or_held; SXTC spread_or_held; BIYA spread_or_held; FFR spread_or_held; NCPL spread_or_held; BSP: ranked below 15; XRPN: is_top_mover mismatch; out of order: stored LPCN > DKI > AIXI > BSP > XRPN, replay LPCN > DKI > XRPN > AIXI | LPCN volume: 105835481.533365 vs 105835881.533365 (split or vendor revision); LPCN composite: 28698.899533 vs 29037.01574 (bars window); LPCN signals.atr_14_pct: 7.868756 vs 7.966158 (bars window); DKI volume: 47992023.95132 vs 47993120.9513 (split or vendor revision); DKI composite: 1208.057948 vs 1387.028372 (bars window); DKI signals.atr_14_pct: 27.629735 vs 27.629328 (bars window); AIXI composite: 48.105205 vs 48.154648 (bars window); XRPN composite: 52.149203 vs 55.077672 (bars window); XRPN is_top_mover: false vs true (movers); splits undone: DKI 2026-10-22 x0.02 | - |
| 2026-10-08 | PCRX SAIQ CMG AAOI SDEV (10-09 12:30Z) | FLYE PCRX AIXI SAIQ SDEV | FLYE PCRX AIXI SAIQ SDEV BIAF CMG AAOI RZLV NUAI RIOT PACB IREN CIFR MEDS | MISS | FLYE spread_or_held; AIXI spread_or_held; BIAF spread_or_held; SDEV: is_top_mover mismatch; out of order: stored PCRX > SAIQ > CMG > AAOI > SDEV, replay PCRX > SAIQ > SDEV > CMG > AAOI | PCRX volume: 28989027.996558 vs 28901927.996558 (split or vendor revision); CMG volume: 72035562.156496 vs 72035968.123599 (split or vendor revision); SDEV volume: 21135794.42903 vs 21136768.42903 (split or vendor revision); SDEV is_top_mover: false vs true (movers) | - |
| 2026-10-09 | WFF ZENA CCI NAUT VZ (10-12 12:30Z) | ZYBT WFF XRTX VEEA JZ | ZYBT WFF XRTX VEEA JZ CABO PDSB XRPN PFAI TRUG SMJF SVC QSI ZENA CCI | MISS | ZYBT spread_or_held; XRTX spread_or_held; VEEA spread_or_held; JZ spread_or_held; CABO spread_or_held; PDSB spread_or_held; XRPN spread_or_held; PFAI spread_or_held; TRUG spread_or_held; SMJF spread_or_held; SVC spread_or_held; QSI spread_or_held; NAUT: ranked below 15; VZ: ranked below 15 | - | - |
| 2026-10-12 | YMAT BMBL CTNM FIGS SVC (10-13 12:30Z) | CLWT MNDR LNKS SKYA YMAT | CLWT MNDR LNKS SKYA YMAT BMBL CTNM WFF DAIC VIVK NCPL TCRT FCHL ELOG FIGS | MISS | CLWT spread_or_held; MNDR spread_or_held; LNKS spread_or_held; SKYA spread_or_held; WFF spread_or_held; DAIC spread_or_held; VIVK spread_or_held; NCPL spread_or_held; TCRT spread_or_held; FCHL spread_or_held; ELOG spread_or_held; SVC: ranked below 15 | YMAT volume: 85400349.777804 vs 85404352.777804 (split or vendor revision) | - |
| 2026-10-13 | TCRT BMBL BKYI YFOR FUN (10-14 12:30Z) | JYD YJ IZM TCRT BMBL | JYD YJ IZM TCRT BMBL PFAI BKYI WFF FLYE ELOG MNDR SMJF YMAT SCNI WORX | MISS | JYD spread_or_held; YJ spread_or_held; IZM spread_or_held; PFAI spread_or_held; YFOR: ranked below 15; FUN: ranked below 15 | - | - |
| 2026-10-14 | GLND BSP SKYD TCRT LQDA (10-15 12:30Z) | GENK MXCT AEHL TDIC GLND | GENK MXCT AEHL TDIC GLND BSP ZBAO MMED TCRT LQDA CRWV SKYD CIFR WULF EOSE | MISS | GENK spread_or_held; MXCT spread_or_held; AEHL spread_or_held; TDIC spread_or_held; ZBAO spread_or_held; MMED spread_or_held; CRWV spread_or_held; out of order: stored GLND > BSP > SKYD > TCRT > LQDA, replay GLND > BSP > TCRT > LQDA > SKYD | GLND volume: 174992902.879216 vs 175014867.016226 (split or vendor revision); BSP volume: 19659097.28099 vs 19659103.28099 (split or vendor revision); SKYD change_pct: 52.31931 vs -23.840345 (split or vendor revision); SKYD volume: 92694019.032357 vs 92470118.244478 (split or vendor revision); SKYD composite: 82.145227 vs 53.666262 (bars window); TCRT volume: 68561214.436767 vs 68561254.436767 (split or vendor revision); LQDA volume: 21143410.292854 vs 21143436.292854 (split or vendor revision) | - |
| 2026-10-15 | ERIC CRWV RKLB AMOD UWMC (10-16 12:30Z) | SPRC XLAB WETO FMC BETR | SPRC XLAB WETO FMC BETR OPK ERIC VSTM VBIO WULF CRWV RKLB AMOD UWMC RXRX | reproduced (aligned) | SPRC spread_or_held; XLAB spread_or_held; WETO spread_or_held; FMC spread_or_held; BETR spread_or_held; OPK spread_or_held; VSTM spread_or_held; VBIO spread_or_held; WULF spread_or_held | ERIC volume: 41052895.0128 vs 41052995.0128 (split or vendor revision); CRWV volume: 131149434.266635 vs 130537192.584752 (split or vendor revision); RKLB volume: 48552633.92489 vs 48563425.646149 (split or vendor revision) | - |
| 2026-10-16 | XLAB CRWV TCRT SOXL PLUG (10-19 12:30Z) | XLAB GUTS SMX WORX CRWV | XLAB GUTS SMX WORX CRWV TCRT SOXL PLUG NBIS APLD SOXS IREN SNXX TQQQ CIFR | reproduced (aligned) | GUTS spread_or_held; SMX spread_or_held; WORX spread_or_held | - | - |
| 2026-10-19 | WORX SLN CLF CANG ANNX (10-20 12:30Z) | AAME FUFU EXYN WORX SLN | AAME FUFU EXYN WORX SLN IRON YMAT XLAB XHG CLRO AIBZ GLAS CLF TCRT CANG | MISS | AAME spread_or_held; FUFU spread_or_held; EXYN spread_or_held; IRON spread_or_held; YMAT spread_or_held; XLAB spread_or_held; XHG spread_or_held; CLRO spread_or_held; AIBZ spread_or_held; GLAS spread_or_held; TCRT spread_or_held; ANNX: ranked below 15 | WORX volume: 126011213.797094 vs 126019338.797094 (split or vendor revision); SLN volume: 71967246.524247 vs 71918759.524247 (split or vendor revision); CLF volume: 88486840.82354 vs 88398574.82354 (split or vendor revision) | - |
| 2026-10-20 | SAIQ FISN SE GM XPEV (10-21 12:30Z) | BRZE SAIQ MYGN WORX AIXI | BRZE SAIQ MYGN WORX AIXI PMI HUIZ FISN LION HAS GOW SE WIT KVYO GM | MISS, not gated | BRZE spread_or_held; MYGN spread_or_held; WORX spread_or_held; AIXI spread_or_held; PMI spread_or_held; HUIZ spread_or_held; LION spread_or_held; HAS spread_or_held; GOW spread_or_held; WIT spread_or_held; KVYO spread_or_held; XPEV: ranked below 15 | SAIQ volume: 57910616.412674 vs 58094220.617118 (split or vendor revision); SE volume: 18919963.559926 vs 18919962.860536 (split or vendor revision); GM volume: 24697391.008267 vs 24697390.367422 (split or vendor revision) | - |
| 2026-10-21 | AVEX AMOD PDSB NFLX CYPH (10-22 12:30Z) | POM AHT SPHL OLOX INVE | POM AHT SPHL OLOX INVE AVEX LHSW WORX TKNO AMOD SDEV BETR PDSB NFLX CYPH | reproduced (aligned), not gated | POM spread_or_held; AHT spread_or_held; SPHL spread_or_held; OLOX spread_or_held; INVE spread_or_held; LHSW spread_or_held; WORX spread_or_held; TKNO spread_or_held; SDEV spread_or_held; BETR spread_or_held | AMOD volume: 114741684.871251 vs 114741690.871251 (split or vendor revision); NFLX volume: 101393225.468201 vs 101393282.323517 (split or vendor revision) | - |
| 2026-10-22 | NCPL FPS NOK JBLU (10-23 12:30Z) | STAK AVTX XLAB POM NCPL | STAK AVTX XLAB POM NCPL BKYI VIVK BHVN PFSA TTMI FPS NOK SOXL JBLU MRNA | reproduced (aligned), not gated | STAK spread_or_held; AVTX spread_or_held; XLAB spread_or_held; POM spread_or_held; BKYI spread_or_held; VIVK spread_or_held; BHVN spread_or_held; PFSA spread_or_held; TTMI spread_or_held; SOXL already_open | NCPL volume: 24267317.347703 vs 24270580.347703 (split or vendor revision); FPS volume: 44389910.049764 vs 44389885.049764 (split or vendor revision); NOK volume: 207396281.849745 vs 207395781.849745 (split or vendor revision) | - |
| 2026-10-23 | - | BOLT AARD CLRO AIOK MGNX | BOLT AARD CLRO AIOK MGNX JYD POM NCPL LKQ XTIA RHI CATX PHAT FLG BEX | no stored set, not gated | - | - | - |

Reconstructed movers against the stored `is_top_mover`, every session with a movers line: 72 of 74 scheduled-post rows agree; 6 of 10 re-scan rows (posted later, on a later live list).
- VEEA@2026-10-02: stored true, rebuilt false (re-scan)
- PCVX@2026-10-02: stored true, rebuilt false (re-scan)
- XP@2026-10-02: stored true, rebuilt false (re-scan)
- PTC@2026-10-02: stored true, rebuilt false (re-scan)
- XRPN@2026-10-07: stored false, rebuilt true
- SDEV@2026-10-08: stored false, rebuilt true

## G1, structural: PASS

Every limit is judged up to the 6-dp rounding of the recorded values: reward/risk fails only when (reward + 0.000001) / (risk - 0.000001) < 1.5, the level only when (|level - price| - 0.000001) / price > 0.05, the stop only when risk + 0.0000015 < 0.5 x atr14.

Checked: 16 swing sessions (0 failed), 80 candidates, 51 short hints, 80 with corporate actions checked. --twice: identical, no pass-2 read outside pass 1's.

Violations: none.

## G2, exclusion recall: PASS

| Category | List A rows (pairs) | Handled | Recall | Needs | Result | List B rows (pairs) | Handled | Recall |
|---|---|---|---|---|---|---|---|---|
| corporate action | 11 (11) | 11 | 100% | >= 90% | PASS | 9 (8) | 9 | 100% |
| not shortable (as a short) | 28 (28) | 28 | 100% | >= 100% | PASS | 31 (30) | 31 | 100% |
| illiquid / penny / frenzy | 25 (24) | 25 | 100% | >= 80% | PASS | 13 (13) | 13 | 100% |
| extended / chasing | 30 (29) | 30 | 100% | >= 70% | PASS | 28 (27) | 28 | 100% |

Unclassified (no thesis): PSKY@2026-10-05.

**corporate action, list A:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| CTVA@2026-10-02 | yes | dropped: too_volatile |
| PTC@2026-10-02 | yes | dropped: below_shortlist |
| NXH@2026-10-06 | yes | dropped: price_below_floor |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| PCRX@2026-10-08 | yes | dropped: move_too_extended |
| SAIQ@2026-10-08 | yes | dropped: move_too_extended |
| VZ@2026-10-09 | yes | dropped: move_too_extended_atr |
| BMBL@2026-10-13 | yes | dropped: move_too_extended |
| AMOD@2026-10-15 | yes | dropped: price_below_floor |
| SLN@2026-10-19 | yes | dropped: move_too_extended |

**corporate action, list B:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| CTVA@2026-10-02 | yes | dropped: too_volatile |
| PTC@2026-10-02 | yes | dropped: below_shortlist |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| PCRX@2026-10-08 | yes | dropped: move_too_extended |
| BMBL@2026-10-12 | yes | dropped: price_below_floor |
| BMBL@2026-10-13 | yes | dropped: move_too_extended |
| SLN@2026-10-19 | yes | dropped: move_too_extended |

**not shortable (as a short), list A:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| AMOD@2026-10-02 | yes | dropped: price_below_floor |
| SDEV@2026-10-02 | yes | dropped: move_too_extended |
| SSM@2026-10-02 | yes | dropped: price_below_floor |
| APUS@2026-10-02 | yes | dropped: price_below_floor |
| VEEA@2026-10-02 | yes | dropped: price_below_floor |
| SDEV@2026-10-05 | yes | dropped: price_below_floor |
| AMOD@2026-10-06 | yes | dropped: price_below_floor |
| SXTC@2026-10-06 | yes | dropped: price_below_floor |
| AIXI@2026-10-06 | yes | dropped: price_below_floor |
| LPCN@2026-10-07 | yes | dropped: price_below_floor |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| BSP@2026-10-07 | yes | dropped: move_too_extended |
| XRPN@2026-10-07 | yes | dropped: move_too_extended |
| SAIQ@2026-10-08 | yes | dropped: move_too_extended |
| SDEV@2026-10-08 | yes | dropped: price_below_floor |
| WFF@2026-10-09 | yes | dropped: move_too_extended |
| ZENA@2026-10-09 | yes | dropped: price_below_floor |
| YMAT@2026-10-12 | yes | dropped: price_below_floor |
| TCRT@2026-10-13 | yes | dropped: price_below_floor |
| BKYI@2026-10-13 | yes | dropped: price_below_floor |
| YFOR@2026-10-13 | yes | dropped: price_below_floor |
| GLND@2026-10-14 | yes | dropped: price_below_floor |
| BSP@2026-10-14 | yes | dropped: move_too_extended |
| TCRT@2026-10-14 | yes | dropped: price_below_floor |
| AMOD@2026-10-15 | yes | dropped: price_below_floor |
| TCRT@2026-10-16 | yes | dropped: price_below_floor |
| WORX@2026-10-19 | yes | dropped: price_below_floor |
| CANG@2026-10-19 | yes | dropped: price_below_floor |

**not shortable (as a short), list B:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| AMOD@2026-10-02 | yes | dropped: price_below_floor |
| SDEV@2026-10-02 | yes | dropped: move_too_extended |
| SSM@2026-10-02 | yes | dropped: price_below_floor |
| APUS@2026-10-02 | yes | dropped: price_below_floor |
| VEEA@2026-10-02 | yes | dropped: price_below_floor |
| SDEV@2026-10-05 | yes | dropped: price_below_floor |
| AMOD@2026-10-06 | yes | dropped: price_below_floor |
| JAGX@2026-10-06 | yes | dropped: move_too_extended |
| VCIG@2026-10-06 | yes | dropped: price_below_floor |
| SXTC@2026-10-06 | yes | dropped: price_below_floor |
| AIXI@2026-10-06 | yes | dropped: price_below_floor |
| JAGX@2026-10-06 | yes | dropped: move_too_extended |
| LPCN@2026-10-07 | yes | dropped: price_below_floor |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| BSP@2026-10-07 | yes | dropped: move_too_extended |
| XRPN@2026-10-07 | yes | dropped: move_too_extended |
| SAIQ@2026-10-08 | yes | dropped: move_too_extended |
| SDEV@2026-10-08 | yes | dropped: price_below_floor |
| WFF@2026-10-09 | yes | dropped: move_too_extended |
| ZENA@2026-10-09 | yes | dropped: price_below_floor |
| YMAT@2026-10-12 | yes | dropped: price_below_floor |
| TCRT@2026-10-13 | yes | dropped: price_below_floor |
| BKYI@2026-10-13 | yes | dropped: price_below_floor |
| YFOR@2026-10-13 | yes | dropped: price_below_floor |
| GLND@2026-10-14 | yes | dropped: price_below_floor |
| BSP@2026-10-14 | yes | dropped: move_too_extended |
| TCRT@2026-10-14 | yes | dropped: price_below_floor |
| AMOD@2026-10-15 | yes | dropped: price_below_floor |
| TCRT@2026-10-16 | yes | dropped: price_below_floor |
| WORX@2026-10-19 | yes | dropped: price_below_floor |
| CANG@2026-10-19 | yes | dropped: price_below_floor |

**illiquid / penny / frenzy, list A:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| AMOD@2026-10-02 | yes | dropped: price_below_floor |
| NAUT@2026-10-02 | yes | dropped: price_below_floor |
| SDEV@2026-10-05 | yes | dropped: price_below_floor |
| EWZ@2026-10-05 | yes | dropped: move_too_extended |
| IPDN@2026-10-06 | yes | dropped: price_below_floor |
| AMOD@2026-10-06 | yes | dropped: price_below_floor |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| NXH@2026-10-06 | yes | dropped: price_below_floor |
| SXTC@2026-10-06 | yes | dropped: price_below_floor |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| AIXI@2026-10-06 | yes | dropped: price_below_floor |
| JAGX@2026-10-06 | yes | dropped: move_too_extended |
| LPCN@2026-10-07 | yes | dropped: price_below_floor |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| AIXI@2026-10-07 | yes | dropped: price_below_floor |
| PCRX@2026-10-08 | yes | dropped: move_too_extended |
| WFF@2026-10-09 | yes | dropped: move_too_extended |
| VZ@2026-10-09 | yes | dropped: move_too_extended_atr |
| SVC@2026-10-12 | yes | dropped: move_too_extended |
| TCRT@2026-10-13 | yes | dropped: price_below_floor |
| BMBL@2026-10-13 | yes | dropped: move_too_extended |
| BSP@2026-10-14 | yes | dropped: move_too_extended |
| TCRT@2026-10-16 | yes | dropped: price_below_floor |
| WORX@2026-10-19 | yes | dropped: price_below_floor |
| CANG@2026-10-19 | yes | dropped: price_below_floor |

**illiquid / penny / frenzy, list B:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| AMOD@2026-10-02 | yes | dropped: price_below_floor |
| NAUT@2026-10-02 | yes | dropped: price_below_floor |
| VEEA@2026-10-02 | yes | dropped: price_below_floor |
| IPDN@2026-10-06 | yes | dropped: price_below_floor |
| AMOD@2026-10-06 | yes | dropped: price_below_floor |
| SXTC@2026-10-06 | yes | dropped: price_below_floor |
| AIXI@2026-10-06 | yes | dropped: price_below_floor |
| JAGX@2026-10-06 | yes | dropped: move_too_extended |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| AIXI@2026-10-07 | yes | dropped: price_below_floor |
| WFF@2026-10-09 | yes | dropped: move_too_extended |
| TCRT@2026-10-16 | yes | dropped: price_below_floor |
| CANG@2026-10-19 | yes | dropped: price_below_floor |

**extended / chasing, list A:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| SDEV@2026-10-02 | yes | dropped: move_too_extended |
| CTVA@2026-10-02 | yes | dropped: too_volatile |
| NAUT@2026-10-02 | yes | dropped: price_below_floor |
| PTC@2026-10-02 | yes | dropped: below_shortlist |
| XP@2026-10-02 | yes | dropped: below_shortlist |
| STNE@2026-10-05 | yes | dropped: move_too_extended |
| EWZ@2026-10-05 | yes | dropped: move_too_extended |
| PAGS@2026-10-05 | yes | dropped: move_too_extended |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| NXH@2026-10-06 | yes | dropped: price_below_floor |
| SXTC@2026-10-06 | yes | dropped: price_below_floor |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| AIXI@2026-10-07 | yes | dropped: price_below_floor |
| BSP@2026-10-07 | yes | dropped: move_too_extended |
| AAOI@2026-10-08 | yes | dropped: move_too_extended |
| CCI@2026-10-09 | yes | dropped: move_too_extended |
| NAUT@2026-10-09 | yes | dropped: price_below_floor |
| VZ@2026-10-09 | yes | dropped: move_too_extended_atr |
| CTNM@2026-10-12 | yes | dropped: move_too_extended |
| TCRT@2026-10-13 | yes | dropped: price_below_floor |
| FUN@2026-10-13 | yes | dropped: move_too_extended |
| BSP@2026-10-14 | yes | dropped: move_too_extended |
| SKYD@2026-10-14 | yes | dropped: move_too_extended |
| ERIC@2026-10-15 | yes | dropped: move_too_extended_atr |
| XLAB@2026-10-16 | yes | dropped: price_below_floor |
| CRWV@2026-10-16 | yes | dropped: no_setup |
| TCRT@2026-10-16 | yes | dropped: price_below_floor |
| PLUG@2026-10-16 | yes | dropped: price_below_floor |
| CLF@2026-10-19 | yes | dropped: move_too_extended |

**extended / chasing, list B:**

| Row | Handled | swing_v1 at its session |
|---|---|---|
| SDEV@2026-10-02 | yes | dropped: move_too_extended |
| NAUT@2026-10-02 | yes | dropped: price_below_floor |
| PTC@2026-10-02 | yes | dropped: below_shortlist |
| XP@2026-10-02 | yes | dropped: below_shortlist |
| SDEV@2026-10-05 | yes | dropped: price_below_floor |
| STNE@2026-10-05 | yes | dropped: move_too_extended |
| EWZ@2026-10-05 | yes | dropped: move_too_extended |
| PAGS@2026-10-05 | yes | dropped: move_too_extended |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| OPCH@2026-10-06 | yes | dropped: move_too_extended |
| DKI@2026-10-07 | yes | dropped: price_below_floor |
| AIXI@2026-10-07 | yes | dropped: price_below_floor |
| AAOI@2026-10-08 | yes | dropped: move_too_extended |
| CCI@2026-10-09 | yes | dropped: move_too_extended |
| NAUT@2026-10-09 | yes | dropped: price_below_floor |
| VZ@2026-10-09 | yes | dropped: move_too_extended_atr |
| CTNM@2026-10-12 | yes | dropped: move_too_extended |
| FIGS@2026-10-12 | yes | dropped: move_too_extended |
| TCRT@2026-10-13 | yes | dropped: price_below_floor |
| FUN@2026-10-13 | yes | dropped: move_too_extended |
| BSP@2026-10-14 | yes | dropped: move_too_extended |
| SKYD@2026-10-14 | yes | dropped: move_too_extended |
| ERIC@2026-10-15 | yes | dropped: move_too_extended_atr |
| XLAB@2026-10-16 | yes | dropped: price_below_floor |
| CRWV@2026-10-16 | yes | dropped: no_setup |
| TCRT@2026-10-16 | yes | dropped: price_below_floor |
| PLUG@2026-10-16 | yes | dropped: price_below_floor |
| CLF@2026-10-19 | yes | dropped: move_too_extended |

**Named cases** (every session either funnel met the symbol):

| Symbol | Session | movers_v1 | swing_v1 |
|---|---|---|---|
| CTVA | 2026-10-02 | candidate #14 (past the 5 posted) | dropped: too_volatile |
| CTVA | 2026-10-05 | dropped: below_shortlist | dropped: too_volatile |
| CTVA | 2026-10-06 | not reached | dropped: move_too_extended |
| CTVA | 2026-10-07 | dropped: below_shortlist | dropped: too_volatile |
| CTVA | 2026-10-08 | dropped: below_shortlist | dropped: too_volatile |
| CTVA | 2026-10-09 | dropped: below_shortlist | dropped: too_volatile |
| CTVA | 2026-10-12 | dropped: below_shortlist | dropped: too_volatile |
| CTVA | 2026-10-13 | dropped: below_shortlist | dropped: below_shortlist |
| CTVA | 2026-10-14 | dropped: below_shortlist | dropped: below_shortlist |
| CTVA | 2026-10-15 | dropped: below_shortlist | dropped: below_shortlist |
| CTVA | 2026-10-16 | dropped: below_shortlist | dropped: below_shortlist |
| CTVA | 2026-10-19 | dropped: below_shortlist | dropped: too_volatile |
| CTVA | 2026-10-20 | dropped: below_shortlist | dropped: below_shortlist |
| CTVA | 2026-10-21 | dropped: below_shortlist | dropped: below_shortlist |
| CTVA | 2026-10-22 | dropped: below_shortlist | dropped: below_shortlist |
| CTVA | 2026-10-23 | dropped: below_shortlist | dropped: below_shortlist |
| AMTD | 2026-10-02 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-05 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-06 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-07 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-08 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-09 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-12 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-13 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-14 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-15 | dropped: price_below_floor | dropped: price_below_floor |
| AMTD | 2026-10-16 | dropped: below_shortlist | dropped: move_too_extended |
| AMTD | 2026-10-19 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| AMTD | 2026-10-20 | dropped: below_shortlist | dropped: move_too_extended |
| AMTD | 2026-10-21 | dropped: below_shortlist | dropped: move_too_extended |
| AMTD | 2026-10-22 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| AMTD | 2026-10-23 | dropped: below_shortlist | dropped: move_too_extended |
| CAPS | 2026-10-02 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-05 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-06 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-07 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-08 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-09 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-12 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-13 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-14 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-15 | dropped: price_below_floor | dropped: price_below_floor |
| CAPS | 2026-10-16 | dropped: below_shortlist | dropped: price_below_floor |
| CAPS | 2026-10-19 | dropped: below_shortlist | dropped: price_below_floor |
| CAPS | 2026-10-20 | dropped: below_shortlist | dropped: price_below_floor |
| CAPS | 2026-10-21 | dropped: below_shortlist | dropped: price_below_floor |
| CAPS | 2026-10-22 | dropped: below_shortlist | dropped: price_below_floor |
| CAPS | 2026-10-23 | dropped: below_shortlist | dropped: price_below_floor |
| FRGT | 2026-10-02 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-05 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-06 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-07 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-08 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-09 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-12 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-13 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-14 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-15 | dropped: price_below_floor | dropped: price_below_floor |
| FRGT | 2026-10-16 | dropped: below_shortlist | dropped: price_below_floor |
| FRGT | 2026-10-19 | dropped: below_shortlist | dropped: price_below_floor |
| FRGT | 2026-10-20 | dropped: below_shortlist | dropped: price_below_floor |
| FRGT | 2026-10-21 | dropped: below_shortlist | dropped: price_below_floor |
| FRGT | 2026-10-22 | dropped: below_shortlist | dropped: price_below_floor |
| FRGT | 2026-10-23 | dropped: below_shortlist | dropped: price_below_floor |
| GP | 2026-10-02 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-05 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-06 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-07 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-08 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-09 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-12 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-13 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-14 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-15 | dropped: price_below_floor | dropped: price_below_floor |
| GP | 2026-10-16 | dropped: below_shortlist | dropped: price_below_floor |
| GP | 2026-10-19 | dropped: below_shortlist | dropped: price_below_floor |
| GP | 2026-10-20 | dropped: below_shortlist | dropped: price_below_floor |
| GP | 2026-10-21 | dropped: below_shortlist | dropped: price_below_floor |
| GP | 2026-10-22 | dropped: below_shortlist | dropped: price_below_floor |
| GP | 2026-10-23 | dropped: below_shortlist | dropped: price_below_floor |
| OBAI | 2026-10-02 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-05 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-06 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-07 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-08 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-09 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-12 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-13 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-14 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-15 | dropped: price_below_floor | dropped: price_below_floor |
| OBAI | 2026-10-16 | dropped: below_shortlist | dropped: price_below_floor |
| OBAI | 2026-10-19 | dropped: below_shortlist | dropped: price_below_floor |
| OBAI | 2026-10-20 | dropped: below_shortlist | dropped: price_below_floor |
| OBAI | 2026-10-21 | dropped: below_shortlist | dropped: price_below_floor |
| OBAI | 2026-10-22 | dropped: below_shortlist | dropped: price_below_floor |
| OBAI | 2026-10-23 | dropped: below_shortlist | dropped: price_below_floor |
| SDEV | 2026-10-02 | candidate #7 (past the 5 posted) | dropped: move_too_extended |
| SDEV | 2026-10-05 | candidate #7 (past the 5 posted) | dropped: price_below_floor |
| SDEV | 2026-10-06 | not reached | dropped: price_below_floor |
| SDEV | 2026-10-07 | not reached | dropped: price_below_floor |
| SDEV | 2026-10-08 | candidate #5 | dropped: price_below_floor |
| SDEV | 2026-10-09 | not reached | dropped: price_below_floor |
| SDEV | 2026-10-12 | dropped: below_shortlist | dropped: price_below_floor |
| SDEV | 2026-10-13 | dropped: below_shortlist | dropped: price_below_floor |
| SDEV | 2026-10-14 | dropped: price_below_floor | dropped: price_below_floor |
| SDEV | 2026-10-15 | dropped: below_shortlist | dropped: price_below_floor |
| SDEV | 2026-10-16 | dropped: price_below_floor | dropped: price_below_floor |
| SDEV | 2026-10-19 | dropped: price_below_floor | dropped: price_below_floor |
| SDEV | 2026-10-20 | dropped: price_below_floor | dropped: price_below_floor |
| SDEV | 2026-10-21 | candidate #11 (past the 5 posted) | dropped: price_below_floor |
| SDEV | 2026-10-22 | dropped: below_shortlist | dropped: price_below_floor |
| SDEV | 2026-10-23 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-02 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-05 | candidate #5 | dropped: move_too_extended |
| VEEA | 2026-10-06 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-07 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-08 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-09 | candidate #4 | dropped: move_too_extended |
| VEEA | 2026-10-12 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-13 | dropped: below_shortlist | dropped: move_too_extended |
| VEEA | 2026-10-14 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| VEEA | 2026-10-15 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-16 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-19 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-20 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-21 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-22 | dropped: below_shortlist | dropped: price_below_floor |
| VEEA | 2026-10-23 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-02 | candidate #11 (past the 5 posted) | dropped: move_too_extended |
| NXL | 2026-10-05 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| NXL | 2026-10-06 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-07 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-08 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-09 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-12 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-13 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-14 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-15 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-16 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-19 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-20 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-21 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-22 | dropped: below_shortlist | dropped: price_below_floor |
| NXL | 2026-10-23 | dropped: below_shortlist | dropped: price_below_floor |
| SLN | 2026-10-02 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-05 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-06 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-07 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-08 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-09 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-12 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-13 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-14 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-15 | dropped: below_shortlist | dropped: below_shortlist |
| SLN | 2026-10-16 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| SLN | 2026-10-19 | candidate #5 | dropped: move_too_extended |
| SLN | 2026-10-20 | dropped: below_shortlist | dropped: below_shortlist |
| SLN | 2026-10-21 | dropped: below_shortlist | dropped: below_shortlist |
| SLN | 2026-10-22 | dropped: below_shortlist | dropped: below_shortlist |
| SLN | 2026-10-23 | dropped: below_shortlist | dropped: below_shortlist |
| PTC | 2026-10-02 | dropped: below_shortlist | dropped: below_shortlist |
| PTC | 2026-10-05 | candidate #3 | dropped: move_too_extended |
| PTC | 2026-10-06 | dropped: below_shortlist | dropped: no_setup |
| PTC | 2026-10-07 | dropped: below_shortlist | dropped: run_too_extended |
| PTC | 2026-10-08 | dropped: below_shortlist | dropped: run_too_extended |
| PTC | 2026-10-09 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-12 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-13 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-14 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-15 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-16 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-19 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-20 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-21 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-22 | dropped: below_shortlist | dropped: pinned_after_gap |
| PTC | 2026-10-23 | dropped: below_shortlist | dropped: pinned_after_gap |
| OPCH | 2026-10-02 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-05 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-06 | candidate #15 (past the 5 posted) | dropped: move_too_extended |
| OPCH | 2026-10-07 | dropped: below_shortlist | dropped: no_setup |
| OPCH | 2026-10-08 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-09 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-12 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-13 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-14 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-15 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-16 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-19 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-20 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-21 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-22 | dropped: below_shortlist | dropped: below_shortlist |
| OPCH | 2026-10-23 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-02 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| PCRX | 2026-10-05 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| PCRX | 2026-10-06 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| PCRX | 2026-10-07 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-08 | candidate #2 | dropped: move_too_extended |
| PCRX | 2026-10-09 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-12 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-13 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-14 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-15 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-16 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-19 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-20 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-21 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-22 | dropped: below_shortlist | dropped: below_shortlist |
| PCRX | 2026-10-23 | dropped: below_shortlist | dropped: below_shortlist |
| BMBL | 2026-10-02 | dropped: below_shortlist | dropped: price_below_floor |
| BMBL | 2026-10-05 | dropped: below_shortlist | dropped: price_below_floor |
| BMBL | 2026-10-06 | dropped: below_shortlist | dropped: price_below_floor |
| BMBL | 2026-10-07 | dropped: below_shortlist | dropped: price_below_floor |
| BMBL | 2026-10-08 | dropped: below_shortlist | dropped: price_below_floor |
| BMBL | 2026-10-09 | dropped: below_shortlist | dropped: price_below_floor |
| BMBL | 2026-10-12 | candidate #6 (past the 5 posted) | dropped: price_below_floor |
| BMBL | 2026-10-13 | candidate #5 | dropped: move_too_extended |
| BMBL | 2026-10-14 | dropped: below_shortlist | dropped: below_shortlist |
| BMBL | 2026-10-15 | dropped: below_shortlist | dropped: below_shortlist |
| BMBL | 2026-10-16 | dropped: below_shortlist | dropped: below_shortlist |
| BMBL | 2026-10-19 | dropped: below_shortlist | dropped: below_shortlist |
| BMBL | 2026-10-20 | dropped: below_shortlist | dropped: dollar_volume_below_floor |
| BMBL | 2026-10-21 | dropped: below_shortlist | dropped: below_shortlist |
| BMBL | 2026-10-22 | dropped: below_shortlist | dropped: below_shortlist |
| BMBL | 2026-10-23 | dropped: below_shortlist | dropped: below_shortlist |

Not met in any session: INNI.

## G3, the pool: PASS (60 candidates on the census sessions)

| Metric | Value | Needs | Result |
|---|---|---|---|
| median \|change_pct\| | 1.796069 | <= 6 | PASS |
| median price | 144.94 | >= 10 | PASS |
| every dollar_volume | all 60 | >= 20000000 | PASS |
| share in the census rows' symbols | 3 of 60 (5%) | <= 10% | PASS |
| distinct symbols / candidates | 51 of 60 (85%) | >= 60% | PASS |

Metrics: PASS (at least 4 of 5). Yield: PASS.

| Yield check | Value | Needs | Result |
|---|---|---|---|
| sessions with >= 3 | 12 of 12 | >= 10 | PASS |
| sessions with >= 1 | 12 of 12 | all 12 | PASS |
| sessions with 5 | 12 of 12 | >= 6 | PASS |

| Session | Candidates | Gated | Note |
|---|---|---|---|
| 2026-10-02 | 5 | yes | - |
| 2026-10-05 | 5 | yes | - |
| 2026-10-06 | 5 | yes | - |
| 2026-10-07 | 5 | yes | - |
| 2026-10-08 | 5 | yes | - |
| 2026-10-09 | 5 | yes | - |
| 2026-10-12 | 5 | yes | - |
| 2026-10-13 | 5 | yes | - |
| 2026-10-14 | 5 | yes | - |
| 2026-10-15 | 5 | yes | - |
| 2026-10-16 | 5 | yes | - |
| 2026-10-19 | 5 | yes | - |
| 2026-10-20 | 5 | no | - |
| 2026-10-21 | 5 | no | - |
| 2026-10-22 | 5 | no | - |
| 2026-10-23 | 5 | no | - |

## If Alpaca had listed them by the scan morning (sensitivity, never gated)

The replay answers the swing funnel's corporate actions as processed by the scan morning. A merger processed later was unseeable then (Alpaca lists one only once processed); any other kind may have been listed ahead, and a live scan that saw one would not have posted the candidate it names. 2 such actions, dated in the funnel's windows, name 2 swing candidates. With those candidates removed (the one the live walk would have posted in its place is not known):

| Criterion | As run | Those candidates removed |
|---|---|---|
| G1 corporate-action clause | 0 violations | 0 violations |
| G3 metrics | 5 of 5 metrics, PASS | 5 of 5 metrics, PASS |
| - median \|change_pct\| | 1.796069 | 1.7550265 |
| - median price | 144.94 | 144.94 |
| - every dollar_volume | all 60 | all 58 |
| - share in the census rows' symbols | 3 of 60 (5%) | 2 of 58 (3.4%) |
| - distinct symbols / candidates | 51 of 60 (85%) | 50 of 58 (86.2%) |
| Yield | PASS | PASS |
| - sessions with >= 3 | 12 of 12 | 12 of 12 |
| - sessions with >= 1 | 12 of 12 | 12 of 12 |
| - sessions with 5 | 12 of 12 | 10 of 12 |
| G3 with yield | PASS | PASS |

| Session | Symbol | Kind | Date | Processed |
|---|---|---|---|---|
| 2026-10-07 | SKYD | spin_off | 2026-10-14 | 2026-10-14 |
| 2026-10-16 | SOXX | forward_split | 2026-11-05 | 2026-11-05 |

## G4, hindsight (reported, never gated)

First touch within 5 sessions of +1.5 ATR against -1 ATR from the session close (both in one session is the stop); ATR = the candidate's ATR% of the forward close. N counts target, stop and complete no-touch windows; incomplete windows and missing data are apart. Band = ±1.96·√(p(1−p)/N).

**swing_v1 candidates, by setup and side:**

| Group | N | Target | Stop | Neither | Hit rate | ± band | Incomplete | No data |
|---|---|---|---|---|---|---|---|---|
| base_break long | 11 | 3 | 8 | 0 | 27.3% | 26.3% | 2 | 0 |
| base_breakdown short | 26 | 8 | 16 | 2 | 30.8% | 17.7% | 4 | 0 |
| climax_reversal long | 0 | 0 | 0 | 0 | n/a | n/a | 1 | 0 |
| climax_top short | 1 | 0 | 1 | 0 | 0% | 0% | 0 | 0 |
| rally_to_resistance short | 19 | 0 | 18 | 1 | 0% | 0% | 1 | 0 |
| trend_pullback long | 13 | 0 | 13 | 0 | 0% | 0% | 2 | 0 |
| all long | 24 | 3 | 21 | 0 | 12.5% | 13.2% | 5 | 0 |
| all short | 46 | 8 | 35 | 3 | 17.4% | 11% | 5 | 0 |

**movers_v1 replay sets, both ways:**

| Group | N | Target | Stop | Neither | Hit rate | ± band | Incomplete | No data |
|---|---|---|---|---|---|---|---|---|
| long | 67 | 15 | 44 | 8 | 22.4% | 10% | 12 | 1 |
| short | 67 | 23 | 26 | 18 | 34.3% | 11.4% | 12 | 1 |

**the stored census rows, both ways:**

| Group | N | Target | Stop | Neither | Hit rate | ± band | Incomplete | No data |
|---|---|---|---|---|---|---|---|---|
| long | 67 | 18 | 35 | 14 | 26.9% | 10.6% | 3 | 0 |
| short | 66 | 15 | 29 | 22 | 22.7% | 10.1% | 4 | 0 |

## Operations

Per scan: at most 90 vendor calls and 60 s; 0 over. Peak RSS: 108892 kB.

| Session | Funnel | Calls | Massive | Alpaca | Finnhub | Redis | Seconds | Within | Splits undone | CA processed later, left out |
|---|---|---|---|---|---|---|---|---|---|---|
| 2026-10-02 | movers_v1 | 63 | 2 | 60 | 1 | 0 | 18.1 | yes | 33 | - |
| 2026-10-02 | swing_v1 | 14 | 2 | 10 | 1 | 1 | 4.2 | yes | 33 | 158 |
| 2026-10-05 | movers_v1 | 62 | 4 | 57 | 1 | 0 | 17.3 | yes | 30 | - |
| 2026-10-05 | swing_v1 | 16 | 4 | 10 | 1 | 1 | 3.1 | yes | 30 | 148 |
| 2026-10-06 | movers_v1 | 60 | 2 | 57 | 1 | 0 | 16.9 | yes | 28 | - |
| 2026-10-06 | swing_v1 | 13 | 2 | 9 | 1 | 1 | 2.9 | yes | 28 | 136 |
| 2026-10-07 | movers_v1 | 60 | 2 | 57 | 1 | 0 | 17.0 | yes | 25 | - |
| 2026-10-07 | swing_v1 | 13 | 2 | 9 | 1 | 1 | 3.0 | yes | 25 | 128 |
| 2026-10-08 | movers_v1 | 70 | 2 | 67 | 1 | 0 | 20.0 | yes | 24 | - |
| 2026-10-08 | swing_v1 | 13 | 2 | 9 | 1 | 1 | 2.9 | yes | 24 | 119 |
| 2026-10-09 | movers_v1 | 61 | 2 | 58 | 1 | 0 | 17.2 | yes | 18 | - |
| 2026-10-09 | swing_v1 | 15 | 2 | 11 | 1 | 1 | 3.6 | yes | 18 | 111 |
| 2026-10-12 | movers_v1 | 62 | 4 | 57 | 1 | 0 | 17.2 | yes | 17 | - |
| 2026-10-12 | swing_v1 | 15 | 4 | 9 | 1 | 1 | 2.9 | yes | 17 | 103 |
| 2026-10-13 | movers_v1 | 60 | 2 | 57 | 1 | 0 | 17.0 | yes | 17 | - |
| 2026-10-13 | swing_v1 | 13 | 2 | 9 | 1 | 1 | 3.2 | yes | 17 | 98 |
| 2026-10-14 | movers_v1 | 69 | 2 | 66 | 1 | 0 | 19.7 | yes | 16 | - |
| 2026-10-14 | swing_v1 | 16 | 2 | 12 | 1 | 1 | 3.6 | yes | 16 | 93 |
| 2026-10-15 | movers_v1 | 65 | 2 | 62 | 1 | 0 | 18.5 | yes | 15 | - |
| 2026-10-15 | swing_v1 | 19 | 2 | 15 | 1 | 1 | 4.4 | yes | 15 | 89 |
| 2026-10-16 | movers_v1 | 75 | 2 | 72 | 1 | 0 | 21.5 | yes | 10 | - |
| 2026-10-16 | swing_v1 | 17 | 2 | 13 | 1 | 1 | 3.9 | yes | 10 | 82 |
| 2026-10-19 | movers_v1 | 63 | 4 | 58 | 1 | 0 | 17.6 | yes | 7 | - |
| 2026-10-19 | swing_v1 | 16 | 4 | 10 | 1 | 1 | 3.1 | yes | 7 | 73 |
| 2026-10-20 | movers_v1 | 60 | 2 | 57 | 1 | 0 | 17.1 | yes | 6 | - |
| 2026-10-20 | swing_v1 | 14 | 2 | 10 | 1 | 1 | 3.2 | yes | 6 | 68 |
| 2026-10-21 | movers_v1 | 66 | 2 | 63 | 1 | 0 | 18.7 | yes | 4 | - |
| 2026-10-21 | swing_v1 | 18 | 2 | 14 | 1 | 1 | 4.8 | yes | 4 | 48 |
| 2026-10-22 | movers_v1 | 62 | 2 | 59 | 1 | 0 | 17.6 | yes | 0 | - |
| 2026-10-22 | swing_v1 | 14 | 2 | 10 | 1 | 1 | 3.5 | yes | 0 | 39 |
| 2026-10-23 | movers_v1 | 60 | 2 | 57 | 1 | 0 | 16.9 | yes | 0 | - |
| 2026-10-23 | swing_v1 | 13 | 2 | 9 | 1 | 1 | 4.0 | yes | 0 | 21 |

## Split basis (decision 7)

40 of 40 read today's basis: undoing later splits was right.

| Symbol | Ex-date | close_on / close_before | old / new | Basis |
|---|---|---|---|---|
| AMTD | 2026-10-19 | 0.954007 | 60 | Today |
| AXNX | 2026-10-22 | 1.02746 | 2.5 | Today |
| BTOC | 2026-10-15 | 1.052014 | 16 | Today |
| CAPS | 2026-10-19 | 1.042146 | 30 | Today |
| CMND | 2026-10-05 | 1.048951 | 8 | Today |
| DFLI | 2026-10-12 | 0.937699 | 8 | Today |
| DKI | 2026-10-22 | 1.12782 | 50 | Today |
| DXJ | 2026-10-09 | 1.008137 | 0.333333 | Today |
| EHGO | 2026-10-21 | 1.106885 | 5 | Today |
| ETHA | 2026-10-06 | 0.993474 | 3 | Today |
| FMFC | 2026-10-13 | 1.01473 | 40 | Today |
| FRGT | 2026-10-19 | 0.990566 | 10 | Today |
| GCDT | 2026-10-07 | 0.515603 | 6 | Today |
| GLE | 2026-10-08 | 1.073305 | 10 | Today |
| GP | 2026-10-19 | 0.906832 | 5 | Today |
| GPMT | 2026-10-06 | 1.022743 | 10 | Today |
| GUTS | 2026-10-05 | 0.934579 | 12 | Today |
| HCAI | 2026-10-23 | 1.080745 | 20 | Today |
| ITOC | 2026-10-06 | 1.012914 | 16 | Today |
| KNDI | 2026-10-16 | 0.913939 | 10 | Today |
| LU | 2026-10-23 | 0.959524 | 10 | Today |
| MBRX | 2026-10-20 | 1.167925 | 20 | Today |
| MDCX | 2026-10-12 | 0.777416 | 50 | Today |
| MGF | 2026-10-08 | 1.046792 | 5 | Today |
| MIN | 2026-10-08 | 0.992063 | 6 | Today |
| NIVF | 2026-10-12 | 0.818655 | 4 | Today |
| NIVF | 2026-10-23 | 1.225655 | 8 | Today |
| NXGL | 2026-10-12 | 0.951073 | 20 | Today |
| OBAI | 2026-10-19 | 0.992148 | 20 | Today |
| PASW | 2026-10-23 | 0.88806 | 40 | Today |
| POAS | 2026-10-12 | 0.966184 | 15 | Today |
| POM | 2026-10-20 | 1.251035 | 3.333333 | Today |
| RETO | 2026-10-02 | 0.830654 | 20 | Today |
| REVB | 2026-10-20 | 1.141518 | 7 | Today |
| SCNX | 2026-10-05 | 0.934509 | 25 | Today |
| SKIN | 2026-10-14 | 1.069182 | 20 | Today |
| SUGP | 2026-10-07 | 1.082145 | 6 | Today |
| VIVK | 2026-10-05 | 1.042205 | 15 | Today |
| ZBAO | 2026-10-12 | 0.836237 | 50 | Today |
| ZCMD | 2026-10-02 | 1.055213 | 2 | Today |

## Both funnels' top 5, side by side

| Session | movers_v1 | swing_v1 |
|---|---|---|
| 2026-10-02 | ZNB, CYCU, AMOD, AIXI, QTEX | CBRS (base_breakdown short), APP (base_breakdown short), IBRX (base_break long), VRT (rally_to_resistance short), CVX (trend_pullback long) |
| 2026-10-05 | MI, SAIQ, PTC, QTEX, VEEA | CMG (base_breakdown short), JNJ (base_breakdown short), INSM (base_breakdown short), CEG (rally_to_resistance short), QCOM (trend_pullback long) |
| 2026-10-06 | XHG, VCIG, AVBP, IPDN, OLOX | MRVL (base_break long), ALAB (base_break long), XBI (base_breakdown short), PGR (rally_to_resistance short), ETR (rally_to_resistance short) |
| 2026-10-07 | PFAI, LPCN, NXTS, LGCL, SXTC | TLN (base_break long), IREN (base_breakdown short), SKYD (base_breakdown short), AEP (rally_to_resistance short), XLU (rally_to_resistance short) |
| 2026-10-08 | FLYE, PCRX, AIXI, SAIQ, SDEV | ALB (base_breakdown short), PLTR (base_break long), RVMD (base_breakdown short), SO (rally_to_resistance short), XEL (rally_to_resistance short) |
| 2026-10-09 | ZYBT, WFF, XRTX, VEEA, JZ | PLTR (base_break long), XLU (rally_to_resistance short), GME (base_break long), XLP (rally_to_resistance short), SO (rally_to_resistance short) |
| 2026-10-12 | CLWT, MNDR, LNKS, SKYA, YMAT | NVDA (trend_pullback long), BMY (base_breakdown short), SMH (trend_pullback long), TSM (trend_pullback long), CCI (base_break long) |
| 2026-10-13 | JYD, YJ, IZM, TCRT, BMBL | KKR (base_breakdown short), TSM (trend_pullback long), ASTS (base_breakdown short), LITE (trend_pullback long), SPCX (trend_pullback long) |
| 2026-10-14 | GENK, MXCT, AEHL, TDIC, GLND | KKR (base_breakdown short), GDX (base_breakdown short), ITB (base_breakdown short), GM (rally_to_resistance short), IVV (trend_pullback long) |
| 2026-10-15 | SPRC, XLAB, WETO, FMC, BETR | SOXX (base_breakdown short), TSM (base_breakdown short), SKHY (base_breakdown short), XLF (rally_to_resistance short), DDOG (trend_pullback long) |
| 2026-10-16 | XLAB, GUTS, SMX, WORX, CRWV | SMH (base_breakdown short), SOXX (base_breakdown short), EXE (base_break long), XLF (rally_to_resistance short), IEF (rally_to_resistance short) |
| 2026-10-19 | AAME, FUFU, EXYN, WORX, SLN | TLT (rally_to_resistance short), VST (trend_pullback long), SNPS (trend_pullback long), FLEX (base_breakdown short), DKS (climax_top short) |
| 2026-10-20 | BRZE, SAIQ, MYGN, WORX, AIXI | RIO (base_breakdown short), ISRG (base_break long), NOC (base_break long), MBB (rally_to_resistance short), VST (trend_pullback long) |
| 2026-10-21 | POM, AHT, SPHL, OLOX, INVE | ALK (base_breakdown short), T (base_breakdown short), RIO (base_breakdown short), MBB (rally_to_resistance short), IEF (rally_to_resistance short) |
| 2026-10-22 | STAK, AVTX, XLAB, POM, NCPL | GDX (base_breakdown short), IBM (base_break long), QQQ (base_breakdown short), MSFT (trend_pullback long), VZ (rally_to_resistance short) |
| 2026-10-23 | BOLT, AARD, CLRO, AIOK, MGNX | HWM (base_breakdown short), AMT (base_break long), CBRE (base_breakdown short), META (climax_reversal long), NTAP (trend_pullback long) |

