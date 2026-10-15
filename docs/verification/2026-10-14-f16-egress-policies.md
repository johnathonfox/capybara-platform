# `F-16`: services that must not reach a vendor are held to an egress allow-list

**Date:** 2026-10-14, 19:17–19:32 ET.
**Host:** `capybara-paper` (devbox overlay; k3s with its embedded kube-router
network policy controller).
**Builds:**
- `de71632`: the policies plus the first form of the check. Deploy run
  [38652238106](https://github.com/johnathonfox/capybara-platform/actions/runs/38652238106).
- `eb579cc`: the check waits for the probe pod's policy to be in force, and
  the build also carries `F-35`. Deploy run
  [38653410912](https://github.com/johnathonfox/capybara-platform/actions/runs/38653410912).

No order was sent.

## What changed

`deploy/k8s/base/networkpolicy.yaml` holds six workloads to an egress
allow-list: bot runners (selected by strategy-controller's managed-by
label), the bot-runtime anchor, mcp-server, web-ui, gateway and
strategy-controller. Each may reach:
- its in-cluster dependencies, by pod label and port;
- DNS;
- NTP (123/UDP);
- strategy-controller only: the API server (6443, and 443 to the
  `kubernetes` Service).

Ingress is untouched. Every devbox deploy now runs
`deploy/runners/check-egress-policy.sh`. A credential-less curl pod labelled
as a bot runner must reach core-api, and must not reach the Alpaca API or a
public HTTPS host.

## What was observed

| Probe from a bot-runner-labelled pod | `de71632` (probed at once) | `eb579cc` (after 15 s) |
|---|---|---|
| `http://core-api:8080/healthz` | 200 | **200** |
| `https://paper-api.alpaca.markets/v2/clock` | **401** (reached) | **000** (no connection) |
| `https://www.google.com/` | 000 | **000** |

**The first run failed the deploy, as the check is meant to.** Alpaca
answered within the pod's first second. The public host, probed last after
an 8 s timeout, did not answer. Between the two runs only the wait changed,
not the policy. So the first run caught the window before kube-router had
programmed the new pod's rules. A bot runner has the same window when it
starts, and it is harmless there, because its binary links no broker client
(`scripts/check_vendor_isolation.py`). The check now waits
`POLICY_SETTLE_SECS` (15) before probing.

**The services under the policies kept working:**
- **The rollout:** every Deployment's `rollout status`, after both deploys.
- **strategy-controller** (Kubernetes API and Postgres): a reconcile pass
  every 30 s across both restarts, logged from 23:17:16Z and from 23:29:51Z.
- **web-ui:** `/readyz` 200 (clock ok), and the page served through Traefik
  from the host, the node IP and `capybara-paper.local`.
- **feed-handlers** (not covered by a policy): SIP authenticated and
  subscribed, with 1,442 trades produced, so the deploy's last step passed.

mcp-server and gateway passed readiness under the same rule shapes.
core-api:8080 and DNS from a policy-bound pod are proven by the probe above.

**`F-35`, deployed in `eb579cc`:** the controller logged no "could not read
the runner ConfigMap" WARN, so it read the anchor's hashed name. No strategy
is active, so no runner was created or rolled.

## Not covered

**agent-runner** must reach LLM providers over HTTPS, which an IP-level
policy cannot tell apart from a broker. It stays on the build-time guarantee
(`check_vendor_isolation.py`: it links no broker client).

**The services that reach vendors by design** carry no policy: core-api,
feed-handlers, scanner, idea-scout, consolidator, gap-stats and bank-sync.
