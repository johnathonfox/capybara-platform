# Issue #225: which of Alpaca's active us_equity assets are warrants, units
# and rights, by the asset's own name and by its symbol's suffix, so the
# scanner's exclusion rule is chosen from the vendor's data rather than
# assumed. `contracts::registry::is_equity_symbol` is a grammar check and
# accepts `CDIOW`, so it cannot be that rule on its own.
#
# Read only: one trading-API GET, no order and no core-api call, so no flat
# check and no teardown. Raw asset objects are printed as sent (one object
# cut from the list response per line) so a few can be kept as fixtures.
# Lists are packed many to a line: a job log is read back by its last 5,000
# lines.
# paper-run-deadline: 300
NEEDS_OPEN=0

code=$(curl -sS -m 120 -o /tmp/assets -w '%{http_code}' \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
  --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
  "$TRADING/v2/assets?status=active&asset_class=us_equity") || code=000
echo "assets HTTP $code bytes $(wc -c < /tmp/assets) sha256 $(sha256sum /tmp/assets | cut -c1-64)"
if [ "$code" != 200 ]; then
  echo "ABORT: $(head -c 300 /tmp/assets)"
  exit 4
fi

# One asset object per line. An asset carries no nested object (its only
# composite field is the `attributes` array), so `},{` only ever falls
# between two assets.
sed 's/^\[//; s/\]$//; s/},{/}\n{/g' /tmp/assets > /tmp/assets.lines

awk '
function str(s, k,   re) {
  re = "\"" k "\":\"[^\"]*\""
  if (match(s, re)) return substr(s, RSTART + length(k) + 4, RLENGTH - length(k) - 5)
  return ""
}
function by_name(n,   l) {
  l = " " tolower(n) " "
  if (l ~ /warrant/) return "W"
  if (l ~ /[^a-z]units?[^a-z]/) return "U"
  if (l ~ /[^a-z]rights?[^a-z]/) return "R"
  return ""
}
function by_symbol(s) {
  if (s ~ /^[A-Z][A-Z][A-Z][A-Z][WUR]$/) return substr(s, 5, 1)
  if (s ~ /\.(WS|WT|W)$/) return "W"
  if (s ~ /\.U$/) return "U"
  if (s ~ /\.(RT|R)$/) return "R"
  return ""
}
function add(list, k, v) { list[k] = (list[k] == "" ? v : list[k] " " v) }
BEGIN { major["NYSE"]; major["NASDAQ"]; major["ARCA"]; major["BATS"]; major["AMEX"] }
{
  total++
  sym = str($0, "symbol"); ex = str($0, "exchange"); nm = str($0, "name")
  if ($0 !~ /"tradable":true/ || !(ex in major)) next
  scannable++; per_ex[ex]++
  if (length(sym) == 5 && sym ~ /^[A-Z]+$/) fifth[substr(sym, 5, 1)]++
  n = by_name(nm); s = by_symbol(sym)
  if (n != "") { name_n[n]++; add(name_list, n, sym); if (raw_n[n]++ < 6) raw[n] = raw[n] "\nRAW " n " " $0 }
  if (s != "") sym_n[s]++
  if (n != "" && s != "" && n == s) agree++
  if (s != "" && n == "") { only_sym++; add(only_sym_list, s, sym "|" nm) }
  if (n != "" && s == "") { only_name++; add(only_name_list, n, sym "|" nm) }
  if (n != "" && s != "" && n != s) { cross++; add(cross_list, n s, sym "|" nm) }
}
function packed(label, v, per,   a, k, i, line) {
  k = split(v, a, " ")
  line = ""
  for (i = 1; i <= k; i++) {
    line = line " " a[i]
    if (i % per == 0) { print label line; line = "" }
  }
  if (line != "") print label line
}
function packed_pairs(label, v, per,   a, k, i, line, j) {
  # entries are "SYM|name words"; split on " " loses the name, so rebuild on "|".
  k = split(v, a, " ")
  line = ""; j = 0
  for (i = 1; i <= k; i++) {
    if (index(a[i], "|") > 0) { j++; if (j > 1 && (j - 1) % per == 0) { print label line; line = "" }; line = line " ;; " a[i] }
    else line = line " " a[i]
  }
  if (line != "") print label line
}
END {
  printf "TOTAL active us_equity %d; scannable (tradable, major exchange) %d\n", total, scannable
  for (e in per_ex) printf "EXCHANGE %s %d\n", e, per_ex[e]
  printf "BYNAME W %d U %d R %d\n", name_n["W"], name_n["U"], name_n["R"]
  printf "BYSYMBOL W %d U %d R %d\n", sym_n["W"], sym_n["U"], sym_n["R"]
  printf "AGREE %d ONLY_SYMBOL %d ONLY_NAME %d CROSS %d\n", agree, only_sym, only_name, cross
  line = "FIFTH_LETTER"; for (c in fifth) line = line " " c "=" fifth[c]; print line
  packed("NAME_W", name_list["W"], 40); packed("NAME_U", name_list["U"], 40); packed("NAME_R", name_list["R"], 40)
  packed_pairs("ONLY_SYMBOL_W", only_sym_list["W"], 8)
  packed_pairs("ONLY_SYMBOL_U", only_sym_list["U"], 8)
  packed_pairs("ONLY_SYMBOL_R", only_sym_list["R"], 8)
  packed_pairs("ONLY_NAME_W", only_name_list["W"], 8)
  packed_pairs("ONLY_NAME_U", only_name_list["U"], 8)
  packed_pairs("ONLY_NAME_R", only_name_list["R"], 8)
  for (c in cross_list) packed_pairs("CROSS_" c, cross_list[c], 8)
  print raw["W"] raw["U"] raw["R"]
}' /tmp/assets.lines

# The scanner's universe tests read these objects as captured (sha256 of the
# object's own bytes, so a copy can be checked): each kind the rule excludes,
# the odd-suffix warrants only a name shows, and the equities whose names
# say "units" or "right" that must survive.
KEEP="CDIOW MOBXW OPENZ NE.WSA ZKPW PSNYW DNMXU ZKPU FVNNR XFLH.RT AMPGZ
AAPL BRK.B MNR ET UNG AMX WDH"
for s in $KEEP; do
  line=$(grep -F "\"symbol\":\"$s\"," /tmp/assets.lines | head -1)
  if [ -z "$line" ]; then echo "KEEP $s absent"; continue; fi
  echo "KEEP $s $(printf '%s' "$line" | sha256sum | cut -c1-64) $line"
done
