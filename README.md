<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="deploy/product/web/brand/lockup-dark.svg">
    <img alt="Phala Pay" src="deploy/product/web/brand/lockup-light.svg" height="48">
  </picture>
</p>

# Phala Pay

Phala Pay is open-source, self-hosted, non-custodial crypto payments software: an API for merchants to
take USDC, USDT, and other ERC-20 tokens with quotes, deposit addresses, signed webhooks, and refunds,
running in an attested confidential VM. Ethereum and Base are live. The design extends to
[other EVM networks](docs/self-hosting.md#adding-another-evm-network).

[Website](https://pay.phala.com) · [Quickstart](https://pay.phala.com/docs/quickstart) ·
[Compare](https://pay.phala.com/compare)

[![CI](https://github.com/Phala-Network/phala-pay/actions/workflows/ci.yml/badge.svg?event=merge_group)](https://github.com/Phala-Network/phala-pay/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Phala-Network/phala-pay?filter=v*)](https://github.com/Phala-Network/phala-pay/releases)
[![License](https://img.shields.io/github/license/Phala-Network/phala-pay)](LICENSE)
[![npm](https://img.shields.io/npm/v/@phala/pay?label=%40phala%2Fpay)](https://www.npmjs.com/package/@phala/pay)
[![PyPI](https://img.shields.io/pypi/v/phala-pay?label=phala-pay)](https://pypi.org/project/phala-pay/)

## What it is

- **An API-only payments service in Stripe's shape.** Merchants create quotes and deposit
  addresses with API keys, and credit their customers from signed `deposit.credited` webhooks.
- **Self-hosted.** You run your own instance in a [dstack](https://github.com/Dstack-TEE/dstack)
  confidential VM on your own Phala Cloud workspace, for your own products and any merchants you serve.
- **Non-custodial.** Payments land in CREATE2 forwarder contracts that can only pay the
  merchant's own treasury. The service holds no funds and sends no transactions.

## What it isn't

- **Not a hosted service.** You run your own instance ([self-hosting](docs/self-hosting.md)). Phala's
  serves only its own products; RedPill takes live payments through it.
- **Not a wallet, exchange, or dashboard.** There is no custody, trading, fiat conversion,
  signup, or merchant UI; merchants use the API and the SDKs.
- **Not a compliance service.** Beyond direct sanctions screening, compliance (KYC, KYT, the
  Travel Rule) is each operator's and merchant's responsibility.

## Quickstart

```sh
curl -fsSL https://pay.phala.com/deploy.sh | bash
```

1. [Deploy your instance](docs/quickstart.md#1-deploy-your-instance) on your own Phala Cloud workspace,
   with the command above.
2. [Set up your account and treasury](docs/quickstart.md#2-set-up-your-account-and-treasury).
3. [Add checkout and the webhook](docs/quickstart.md#3-add-checkout-and-the-webhook) to your app.
4. [Credit a test payment](docs/quickstart.md#4-credit-a-test-payment).
5. [Go live](docs/quickstart.md#5-go-live).

The [self-hosting guide](docs/self-hosting.md) covers the environment repository, merchant onboarding, and
upgrades. To build and run the stack on your machine, use the
[local sandbox](deploy/sandbox/README.md#run-everything-locally).

To see it work, [pay.phala.com](https://pay.phala.com/) has a live demo: a cloud console's
billing page that takes the test tokens of Phala's [staging routes](deploy/phala.md#staging-routes)
on Sepolia and Base Sepolia. The site is static, on Cloudflare Workers; its demo calls an API-only
reference merchant backend at `pay-demo-api.phala.com`, an ordinary merchant account of Phala's
staging instance ([staging reference product](deploy/phala.md#staging-reference-product)).

## Features

- **Quotes**: a locked price and an exact token amount on the customer's own deposit address,
  valid for `(window_start, expires_at]`. One window is open per customer and route; a new quote
  closes the previous window. Late or extra payments, and amounts outside the quote's
  tolerance, are still credited, at spot, within the per-transfer limits.
- **Deposit addresses**: one persistent, rotatable address per customer for every supported token
  on every chain (the same address where the treasury is the same). Quotes use this address;
  other transfers are credited at spot within per-transfer limits.
- **Fast credit, watched to finality**: checkout transaction hints take the instant processing
  path, with credit in seconds at the default confirmation (about 30 seconds after paying on
  Ethereum, about 7 seconds on Base). Unhinted transfers take about five minutes plus confirmation,
  or up to about 70 minutes at an address idle for a while. Every credit is independently verified
  by a second RPC provider and watched to finality: reversed with `deposit.reversed` if a
  reorganization proves
  the payment replaced; one whose transaction leaves the chain with its nonce unspent stays
  credited and not final, within the account's cap on such credit, and raises an operator alert.
- **Signed webhooks**: Standard Webhooks with ed25519 keys per account and mode, derived in the
  CVM and pinned by merchants from TDX attestation.
- **Merchant sweeps and refunds**: merchants sweep forwarders and pay refunds from their own
  wallet or Safe; the service verifies refunds at finality.
- **Many merchants on one instance**: an account for each product, brand, team, or merchant you serve,
  with its own keys, treasury, payment settings, webhooks, and limits. An account's payments can only go
  to its own treasury ([serve multiple merchants](docs/self-hosting.md#serve-multiple-merchants)).
- **Stripe-style API**: test and live modes, secret and restricted keys, idempotency keys, events,
  cursor pagination, and Stripe's error object.
- **Screening and pricing**: sanctions screening against verified OFAC SDN snapshots and
  operator supplements; dual-source Chainlink feed prices and Uniswap V2 TWAP prices with
  freshness and deviation checks.
- **Operable in a CVM**: reproducible images, an attested compose, encrypted WAL-G backups,
  restore mode, Sentry alerts linked to [runbooks](deploy/runbooks/README.md).

## How it works

A merchant's backend creates a quote or a customer's deposit address with its API key; the payer
pays a CREATE2 forwarder that can only pay the merchant's treasury; the service, in an attested
CVM, watches the chain with two RPC providers and sends a signed `deposit.credited` webhook; the
merchant sweeps forwarders to its treasury with its own wallet or Safe.
[How Phala Pay works](docs/overview.md) has the diagram, the payment lifecycle, and who owns what.

## Documentation

| I want to… | Read |
|---|---|
| Get started | [Quickstart](docs/quickstart.md) |
| Understand the model | [How Phala Pay works](docs/overview.md) |
| Add payments to my app | [Integration guide](docs/integration.md), [API reference](https://phala-network.github.io/phala-pay/) |
| Run my own instance | [Self-hosting guide](docs/self-hosting.md), [releases](https://github.com/Phala-Network/phala-pay/releases), [deployment reference](deploy/README.md), [runbooks](deploy/runbooks/README.md) |
| Configure the service | [Service configuration](docs/configuration.md) |
| Read the specification | [Architecture](docs/architecture.md), [design record](docs/design/multi-tenant.md) |

The [documentation index](docs/README.md) lists every document.

## SDKs

| Package | Install | For |
|---|---|---|
| [`@phala/pay`](sdk/js) | `npm install @phala/pay viem` | Framework-free browser checkout, retrieval, wallet, payment URI, icons, formatting, and public types |
| [`@phala/pay-react`](sdk/js-react) | `npm install @phala/pay-react react react-dom` | React checkout components, hooks, icons, and `@phala/pay-react/styles.css` |
| [`@phala/pay-server`](sdk/js-server) | `npm install @phala/pay-server` | Merchant client and API types; offline webhook, pins, address/ledger helpers, and sweep builders at `@phala/pay-server/helpers` |
| [`phala-pay`](sdk/python) | `pip install phala-pay` | The Python backend client, webhook verification, and address pinning |

The SDKs share the service's version: pin the one equal to your instance's version
([compatibility](docs/integration-reference.md#compatibility)). The Python SDK's low-level client is generated
from [crates/topup/openapi.json](crates/topup/openapi.json), the API's OpenAPI document.

## Status

The service and its SDKs are released together under one version: pin the SDK version equal to the
service's. Breaking changes are marked **Breaking** in the [changelog](CHANGELOG.md) and can come in a
minor release.

Phala's production instance,
`https://pay-api.phala.com`, runs v0.18.0 for RedPill with Ethereum USDC, USDT and PHA routes and a Base USDC route.
Staging (`https://pay-api-staging.phala.com`) serves test routes on Sepolia and Base Sepolia.

## Contributing

Contributions are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) covers the development setup,
tests, and pull request conventions, and everyone taking part follows the
[code of conduct](CODE_OF_CONDUCT.md).

## Security

Report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md). Do not open public
issues for them.

## License

[Apache-2.0](LICENSE)
