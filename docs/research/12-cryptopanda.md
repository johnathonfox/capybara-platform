---
title: "I Backtested an AI Crypto Scanner Over 4 Years — Here's What the Data Showed"
type: article
author: "Sean Moran"
publication: "Medium"
year: 2026
priority: 12
status: not-started
url: "https://medium.com/@sean.j.moran/i-used-gpt4o-to-analyse-the-cryptocurrency-market-these-are-my-lessons-learnt-1429d0d9eea0"
tags: [applied, backtesting, scanner, negative-results, sentiment, on-chain]
---

# CryptoPanda

## Claim

<!-- Open-source crypto scanner with a two-stage architecture (cheap
     quant filter → LLM-powered news analysis on shortlisted coins).
     ~$100/mo operating cost. -->

## Evidence presented

<!-- Four years of backtesting results, version-over-version comparisons,
     ablation of paid signal feeds. -->

## Evidence quality

<!-- Single author, no peer review, Medium post — but reports real
     negative results which is harder to fake than positive ones.
     Backtesting methodology assumed honest until inspected. -->

## What's useful

<!-- Negative results worth caching as priors:
     - Santiment ($100/mo) added no measurable correlation improvement
     - CryptoNews API ($70/mo) added no measurable correlation improvement
     - LLM-based news sentiment beat VADER (which was crypto-blind)
     - Two-stage architecture (cheap filter → expensive LLM) keeps cost low

     The two-stage cost-control pattern is portable. -->

## What's hype / skip

<!-- Single-author backtest — independent verification needed before
     trusting the magnitude of any result. -->

## Applicability to Capybara

<!-- Architecture pattern: cheap quant filter → expensive LLM analysis
     on shortlist. Good cost-control prior for any LLM-heavy pipeline.

     Source-cost decisions: don't pay for Santiment / CryptoNews until
     you've verified incremental correlation against a free baseline. -->

## Open questions

<!-- Does the no-improvement-from-paid-feeds finding generalize, or
     was it specific to his scoring system? Worth re-running the
     ablation on your own pipeline before drawing conclusions. -->

## Notes
