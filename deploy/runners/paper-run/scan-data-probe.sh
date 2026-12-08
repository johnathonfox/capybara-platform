# After #364/#365/#366 and the re-deploy of da46a58: the spec routes answer.
# Read only: core-api GETs.
# paper-run-deadline: 60
core GET "/scanner/specs"
expect 200 "specs list"
expect_body '"top-movers"' "top-movers listed"
core GET "/scanner/regular/top-movers"
expect 200 "spec board route (null outside hours)"
core GET "/scanner/regular/nope"
expect 404 "unknown spec"
core GET "/scanner/afterhours"
expect 200 "default board route"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
