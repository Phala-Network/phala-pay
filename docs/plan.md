# Post-launch status

Phala's production instance has been live since October 23, 2026 PDT and runs v0.18.0 on Base
onchain KMS for RedPill. Phala Cloud is integrated but has not taken a live payment yet; the
instance takes no third-party merchants.
[Phala's instance](../deploy/phala.md#production) is the source for the current routes, RPC
providers, limits, and [launch evidence](../deploy/phala.md#launch-evidence). The deterministic
factory is [deployed and verified on Ethereum and Base](../deploy/CONTRACTS.md#mainnet), and
screening uses verified OFAC SDN snapshots with audited operator supplements.

## Gates before widening RedPill access

- Complete the owner's real-money acceptance payment and record the
  [production launch sign-off](../deploy/runbooks/production-launch.md#13-sign-off-checklist),
  including screening supplements, smoke evidence for each route, and a production restore drill
  on the current release. An upgrade's health check or a staging drill does not establish these.
- Decide admission before opening the organization allowlist. Each new quoting organization
  permanently consumes one of the configured historical addresses on each chain it uses. Keep a curated
  allowlist or require paid history and bound new crypto customers per day; plan the
  [capacity release](../deploy/runbooks/address-capacity.md#upgrade-paths) before 70% of the configured per-chain cap.
- Bound daily quote creation per organization and user. Production permits 600 fresh price
  snapshots per price chain per UTC day, shared by all customers; exhausted snapshots return
  `503 price_unavailable`. Confirm the account's open-quote and amount caps with `GET /v1/config`.
- Agree the [production monitoring cadence and stop actions](../deploy/runbooks/production-launch.md#11-pilot-caps-monitoring-and-stop-actions).
  Production has no metrics collector; D=132 deposits/day is operational, and pausing quotes
  does not stop transfers to existing addresses. Verify generated alerts through the
  [admin alerts API](../deploy/runbooks/README.md#manage-alerts) and retain backup/restore evidence.
  Alert delivery is outside the service's ownership; operators manage generated alerts via that API.

## Phala Cloud and follow-ups

Phala Cloud has its integration code, account, treasuries, payment settings and live webhook endpoint.
Its pinned webhook keys and live acceptance, including its first live payment, remain gates.

The production PHA route uses on-chain TWAP and an explicitly opted-in PermissionRequired Kraken
check; its live acceptance remains pending.

Resolve or re-review each vulnerability exception in
[Trivy's policy](../.github/security/trivy-ignore.yaml) before its `expired_at`. Account closure
(design PR 13) and the Phala Cloud self-hosting template remain follow-ups, rather than
prerequisites for RedPill's existing production use.
