# Issue #226: what this host's Massive plan returns from the reference
# endpoints a universe-facts job would read, before any of it is built.
#
# - /v3/reference/tickers (paged): each ticker's `type` (CS, ETF, ADRC,
#   WARRANT, UNIT, RIGHT, ...), joined to Alpaca's scannable assets by
#   symbol. Prints how many join, which do not, and how #225's suffix-and-name
#   rule compares with the vendor's type on the same symbols.
# - /v3/reference/tickers/{t}: whether market cap and shares outstanding come
#   back on this plan, and how fast one call is.
# - /v3/reference/tickers/types and one /v2/snapshot call (#228), status only
#   unless small.
#
# Read only: GETs to Alpaca's trading API and to Massive, no order, no
# core-api call, so no flat check and no teardown. Raw objects for fixtures
# are printed as sent, one per line with the sha256 of its own bytes.
# paper-run-deadline: 600
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com

# mget URL OUT: GET from Massive with the key in a header. Sets $code and
# $secs (curl's total time for the call).
mget() {
  out=$(curl -sS -m 60 -o "$2" -D /tmp/hdr -w '%{http_code} %{time_total}' \
    --variable %MASSIVE_API_KEY \
    --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
    "$1") || out="000 0"
  code=${out% *}
  secs=${out#* }
}

# ---- Alpaca: the scannable assets (tradable, major exchange) -----------------
code=$(curl -sS -m 120 -o /tmp/assets -w '%{http_code}' \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
  --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
  "$TRADING/v2/assets?status=active&asset_class=us_equity") || code=000
echo "alpaca assets HTTP $code bytes $(wc -c < /tmp/assets)"
if [ "$code" != 200 ]; then
  echo "ABORT: $(head -c 300 /tmp/assets)"
  exit 4
fi
sed 's/^\[//; s/\]$//; s/},{/}\n{/g' /tmp/assets | awk '
function str(s, k,   re) {
  re = "\"" k "\":\"[^\"]*\""
  if (match(s, re)) return substr(s, RSTART + length(k) + 4, RLENGTH - length(k) - 5)
  return ""
}
BEGIN { major["NYSE"]; major["NASDAQ"]; major["ARCA"]; major["BATS"]; major["AMEX"] }
$0 ~ /"tradable":true/ && (str($0, "exchange") in major) {
  print str($0, "symbol") "\t" str($0, "exchange") "\t" str($0, "name")
}' > /tmp/alpaca.tsv
echo "alpaca scannable $(wc -l < /tmp/alpaca.tsv)"

# ---- Massive: ticker types ----------------------------------------------------
mget "$M/v3/reference/tickers/types?asset_class=stocks&locale=us" /tmp/types
echo "TYPES HTTP $code $(head -c 4000 /tmp/types)"

# ---- Massive: every active stock ticker, paged ---------------------------------
: > /tmp/massive.tsv
url="$M/v3/reference/tickers?market=stocks&active=true&limit=1000"
page=0
t0=$(date +%s)
while [ -n "$url" ] && [ "$page" -lt 40 ]; do
  page=$((page + 1))
  mget "$url" /tmp/page
  if [ "$code" != 200 ]; then
    echo "TICKERS page $page HTTP $code $(head -c 400 /tmp/page)"
    break
  fi
  sed 's/},{/}\n{/g' /tmp/page | awk '
  function str(s, k,   re) {
    re = "\"" k "\":\"[^\"]*\""
    if (match(s, re)) return substr(s, RSTART + length(k) + 4, RLENGTH - length(k) - 5)
    return ""
  }
  { t = str($0, "ticker"); if (t != "") print t "\t" str($0, "type") "\t" str($0, "primary_exchange") "\t" str($0, "name") }' >> /tmp/massive.tsv
  if [ "$page" = 1 ]; then
    echo "TICKERS page 1 first object: $(sed 's/},{/}\n{/g' /tmp/page | head -1 | head -c 1200)"
  fi
  url=$(grep -o '"next_url":"[^"]*"' /tmp/page | sed 's/^"next_url":"//; s/"$//; s/\\u0026/\&/g')
  sleep 0.3
done
echo "TICKERS pages $page rows $(wc -l < /tmp/massive.tsv) seconds $(( $(date +%s) - t0 )) more=$([ -n "$url" ] && echo yes || echo no)"

# ---- The join, and #225's rule beside the vendor's type -----------------------
awk -F'\t' '
function grammar_ok(s) { return length(s) <= 10 && s ~ /^[A-Z][A-Z.]*$/ && s !~ /\.\./ && s !~ /\.$/ }
function by_suffix(s,   c) {
  if (index(s, ".") > 0) {
    c = substr(s, index(s, ".") + 1)
    if (c ~ /^WS/ || c == "WT" || c == "W") return "W"
    if (c == "U") return "U"
    if (c == "RT" || c == "R") return "R"
    return ""
  }
  if (length(s) == 5) { c = substr(s, 5, 1); if (c ~ /[WUR]/) return c }
  return ""
}
function rule(s, n,   k, l) {
  if (!grammar_ok(s)) return "G"
  k = by_suffix(s); if (k != "") return k
  l = tolower(n); if (l ~ /warrant/) return "W"
  sub(/[ \t]+$/, "", l); if (l ~ / rights?$/) return "R"
  return ""
}
function kind(t) { return t == "WARRANT" ? "W" : t == "UNIT" ? "U" : t == "RIGHT" ? "R" : "" }
function add(name, v) { if (cnt[name]++ < 400) list[name] = list[name] " " v }
FNR == NR { mtype[$1] = $2; mex[$1] = $3; if ($3 ~ /^(XNYS|XNAS|ARCX|BATS|XASE)$/) mmajor[$2]++; next }
{
  sym = $1; n++
  if (!(sym in mtype)) { unjoined++; add("UNJOINED", sym "|" $2); next }
  joined++; t = mtype[sym]; jt[t]++
  r = rule(sym, $3); k = kind(t)
  if (k != "" && r == k) agree++
  else if (k != "" && r == "") { miss++; add("MISS_" t, sym "|" $3) }
  else if (k != "" && r != k) { cross++; add("CROSS", sym "|" t "|" r "|" $3) }
  else if (k == "" && r != "") { falsedrop++; add("FALSEDROP_" t, sym "|" r "|" $3) }
  if (t == "" || t == "OTHER") add("UNTYPED_" t, sym "|" $3)
}
END {
  printf "JOIN alpaca %d joined %d unjoined %d\n", n, joined, unjoined
  line = "MASSIVE_MAJOR_TYPES"; for (t in mmajor) line = line " " t "=" mmajor[t]; print line
  line = "JOINED_TYPES"; for (t in jt) line = line " " t "=" jt[t]; print line
  printf "RULE_VS_TYPE agree %d miss %d cross %d falsedrop %d\n", agree, miss, cross, falsedrop
  for (k in list) {
    m = split(list[k], a, " "); line = ""; j = 0
    for (i = 1; i <= m; i++) {
      if (index(a[i], "|") > 0) { j++; if (j > 1 && (j - 1) % 12 == 0) { print k " (" cnt[k] ")" line; line = "" }; line = line " ;; " a[i] }
      else line = line " " a[i]
    }
    if (line != "") print k " (" cnt[k] ")" line
  }
}' /tmp/massive.tsv /tmp/alpaca.tsv

# ---- Massive: ticker details, one call per symbol -------------------------------
# A large common stock, an ETF, an ADR, a class share, a partnership, the
# unit #225's rule misses, a warrant, a right, and a small cap.
KEEP="AAPL SOXL AMX BRK.B ET ZKPU CDIOW AMPGZ MNR"
first=1
for s in $KEEP; do
  mget "$M/v3/reference/tickers/$s" /tmp/det
  if [ "$first" = 1 ]; then
    echo "DETAIL headers: $(grep -i -v '^set-cookie' /tmp/hdr | tr -d '\r' | tr '\n' '|')"
    first=0
  fi
  body=$(cat /tmp/det)
  fields=$(printf '%s' "$body" | grep -oE '"(type|market_cap|share_class_shares_outstanding|weighted_shares_outstanding|primary_exchange|list_date|active)":[^,}]*' | tr '\n' ' ')
  echo "DETAIL $s HTTP $code secs $secs $fields"
  echo "KEEP detail $s $(printf '%s' "$body" | sha256sum | cut -c1-64) $body"
  sleep 0.3
done

# ---- A small tickers page, kept whole as the list fixture ------------------------
mget "$M/v3/reference/tickers?market=stocks&active=true&limit=6&ticker.gte=ZKPU" /tmp/small
echo "KEEP list-small HTTP $code $(sha256sum < /tmp/small | cut -c1-64) $(cat /tmp/small)"

# ---- #228's snapshot: does this plan serve it? -----------------------------------
mget "$M/v2/snapshot/locale/us/markets/stocks/tickers?tickers=AAPL,SOXL" /tmp/snap
echo "SNAPSHOT HTTP $code bytes $(wc -c < /tmp/snap) $(head -c 1500 /tmp/snap)"
