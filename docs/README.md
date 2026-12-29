# Phala Pay documentation

Documentation is grouped by who reads it. New to Phala Pay? Start with
[How Phala Pay works](overview.md).

## Integrate (merchants)

For a merchant's backend team, connecting an account to an operator's instance.

| Document | What it covers |
|---|---|
| [Quickstart](quickstart.md) | From the operator's first key to a credited test payment, in Node or Python. |
| [Integration guide](integration.md) | How to set up, take a payment, fulfill, sweep, refund, test, go live, and operate. |
| [Integration reference](integration-reference.md) | Payment outcomes, timing, limits, settings, events, delivery, idempotency, and versioning. |
| [Receipts with Stripe](receipts.md) | Optional: credited deposits as paid Stripe invoices, refunds as credit notes. |
| [API reference](https://phala-network.github.io/phala-pay/) | Every endpoint and schema, built from [crates/topup/openapi.json](../crates/topup/openapi.json) ([how it is built](reference/README.md)). |
| [`@phala/pay`](../sdk/js/README.md) | The framework-free browser checkout core. |
| [`@phala/pay-react`](../sdk/js-react/README.md) | React components, hooks, icons, and styles. |
| [`@phala/pay-server`](../sdk/js-server/README.md) | The merchant server client and API types; offline helpers at `@phala/pay-server/helpers`. |
| [`phala-pay`](../sdk/python/README.md) | The Python client. |
| [Integrator sandbox](../deploy/sandbox/README.md) | Scripted payment scenarios, locally or against an operator's test mode. |

## Self-host and operate (operators)

For the operator who runs an instance, onboards merchants, and handles incidents.

| Document | What it covers |
|---|---|
| [Self-hosting guide](self-hosting.md) | The steps, in order, from an environment repository and a verified release to a credited test deposit, and on to going live. |
| [Deployment reference](../deploy/README.md) | GitHub setup, releases and deploys, sealed secrets, attested settings, RPC providers, the custom domain, Sentry, attestation, onboarding, and merchant setup. |
| [Service configuration](configuration.md) | The `topup` commands, flags, and environment. |
| [Contract deployment](../deploy/CONTRACTS.md) | Deploying and verifying the deterministic forwarder factory on a chain. |
| [Backup and restore](../deploy/RESTORE.md) | WAL-G backups, the restore-check variant, restores, and drills. |
| [Runbooks](../deploy/runbooks/README.md) | One runbook per alert or incident, and the alert index. |
| [Phala's instance](../deploy/phala.md) | Production and staging, live routes and limits, launch evidence, the reference product behind the demo, and onboarding policy. |

## Reference

| Document | What it covers |
|---|---|
| [Architecture](architecture.md) | The specification: trust model, contracts, schema, state machine, chain reads, quotes, webhooks, API, reconciliation, deployment, and policies. |
| [Forwarder contracts](../contracts/README.md) | The `ForwarderFactory` and forwarder model, flush semantics, and tests. |
| [Database migrations](../crates/topup/migrations/README.md) | Database roles and grants, and what each migration changes. |
| [Changelog](../CHANGELOG.md) | Each release's integrator-visible changes to the HTTP API, webhooks, and SDKs (the SDKs' releases before v0.5.0: [JS](../sdk/js/CHANGELOG.md), [Python](../sdk/python/CHANGELOG.md)). |

## Design and internals

| Document | What it covers |
|---|---|
| [How Phala Pay works](overview.md) | The model, the payment lifecycle, and who owns what. |
| [Design: multi-tenant Phala Pay](design/multi-tenant.md) | The decision record behind the current design, with its amendments. |
| [Design: per-account payment settings](design/payment-settings.md) | The decision record for payment settings (v0.6.0); current usage is in the integration guide. |
| [Design: deployment configuration](design/deploy-config.md) | The configuration decision record (v0.3.0); its RPC schema is superseded by chain reads. |
| [Design: chain reads](design/chain-reads.md) | Read/verify endpoints, dual coverage, checkpoints and operator compatibility; current operations are in the [RPC runbook](../deploy/RPC.md). |
| [Design: SDK ergonomics](design/sdk-ergonomics.md) | Implemented: server client, pins, setup, checkout handoff, ledger recipes, and the owner’s compatibility decision. |
| [Plan: Go SDK](design/go-sdk.md) | Proposed backend scope, security parity, generation and release decisions, and acceptance gates; not implemented. |
| [Post-launch status](plan.md) | RedPill live, Phala Cloud integrated without a live payment yet, and gates before widening production access. |

## Contributing

[CONTRIBUTING.md](../CONTRIBUTING.md) covers the development setup, tests, conventions, and
releases. Report vulnerabilities as described in [SECURITY.md](../SECURITY.md).

RPC queue performance evidence and concurrent migration behavior are recorded in
[Concurrent migration recovery](design/db-api-query-plans.md).
