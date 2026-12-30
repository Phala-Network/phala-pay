/**
 * What a source states: "partially" where it states the value only in part. A value with no source to
 * state it is NOT_STATED, beside the documentation that was read for it.
 */
export type CellStatus = "verified" | "partially";
export interface Cell { text: string; sources: readonly string[]; status: CellStatus }
/** A product, or Phala Pay, with a value for each dimension `K`. */
export interface Vendor<K extends string = never> {
  id: string; name: string;
  /** The product compared, or another name, under the name in a table's head. */
  detail?: string;
  cells: Record<K, Cell>;
}
export interface Dimension<K extends string> { key: K; label: string }
/** Every value was read in its source on this date. */
export const COMPARE_ACCESSED = "2026-12-30";

type SharedKey = "custody" | "selfHosted" | "fees" | "chains" | "refunds" | "api";
type SelfHostedKey = SharedKey | "keys" | "addresses" | "merchants" | "dashboard" | "run" | "attestation";
type HostedKey = SharedKey | "speed" | "onboarding" | "payoutToOwnWallet";

const cell = (text: string, sources: readonly string[], status: CellStatus = "verified"): Cell => ({ text, sources, status });
const NOT_STATED = "Not stated";

// The self-hosted projects at their latest release on COMPARE_ACCESSED: their documentation, and
// their source at that release's tag where the documentation does not say.
const SELF_HOSTED_RELEASES = { "BTCPay Server": "2.5.1", EPUSDT: "2.1.10", Bitcart: "0.11.2.0", SHKeeper: "2.5.32" };
export const SELF_HOSTED_CHECKED = Object.entries(SELF_HOSTED_RELEASES).map(([name, version]) => `${name} ${version}`);
const btcpay = "https://docs.btcpayserver.org";
const epusdt = "https://epusdt.com";
const epusdtSource = `https://github.com/GMWalletApp/epusdt/blob/v${SELF_HOSTED_RELEASES.EPUSDT}`;
const bitcart = "https://docs.bitcart.ai";
const bitcartSource = `https://github.com/bitcart/bitcart/blob/${SELF_HOSTED_RELEASES.Bitcart}`;
const shkeeperSource = `https://github.com/vsys-host/shkeeper.io/blob/v${SELF_HOSTED_RELEASES.SHKeeper}`;
const shkeeper = "https://github.com/vsys-host/shkeeper-docs/blob/main/docs";

const selfHosted: Vendor<SelfHostedKey>[] = [
  {
    id: "btcpay", name: "BTCPay Server",
    cells: {
      custody: cell("Non-custodial; “payments go directly to your wallet”", [`${btcpay}/FAQ/General/`]),
      keys: cell("With you; the server needs only your wallet’s public key. On the server for a hot wallet or a Lightning node", [`${btcpay}/FAQ/General/`]),
      selfHosted: cell("Yes, self-hosted; MIT license", [`${btcpay}/FAQ/General/`]),
      fees: cell("No transaction fees", [`${btcpay}/FAQ/General/`]),
      chains: cell("Bitcoin, Lightning; community altcoins, incl. USDt on Liquid and, by plugin, on TRON", [`${btcpay}/FAQ/Altcoin/`]),
      addresses: cell("No; a new address for each invoice", [`${btcpay}/FAQ/General/`]),
      refunds: cell("Built-in refunds via pull payments; merchant signs payout", [`${btcpay}/Refund/`]),
      merchants: cell("Yes; any number of users and stores", [`${btcpay}/FAQ/Deployment/`]),
      dashboard: cell("Dashboard; plugins for WooCommerce, Shopify, PrestaShop, Magento, and others", [`${btcpay}/Dashboard/`, `${btcpay}/UseCase/`]),
      run: cell("A server with 2 GB of RAM and 80 GB of storage, for a pruned Bitcoin node and a Lightning node", [`${btcpay}/FAQ/Deployment/`]),
      api: cell("Greenfield REST API; webhooks signed with HMAC-SHA256", [`${btcpay}/API/Greenfield/v1/`, `${btcpay}/Development/ecommerce-integration-guide/`]),
      attestation: cell(NOT_STATED, [`${btcpay}/FAQ/General/`]),
    },
  },
  {
    id: "epusdt", name: "EPUSDT", detail: "Also GM Pay",
    cells: {
      custody: cell("Direct on-chain payments go to your receiving address", [`${epusdt}/guide/intro`]),
      keys: cell("With you; the server holds your addresses to watch, and does not import private keys", [`${epusdtSource}/src/controller/admin/wallet_controller.go`]),
      selfHosted: cell("Yes, self-hosted; AGPL-3.0 license", [`${epusdtSource}/LICENSE`]),
      fees: cell(NOT_STATED, [`${epusdt}/guide/intro`]),
      chains: cell("USDT and TRX on TRON; USDT, USDC, or native coins on 15 more networks, incl. Ethereum, BNB Smart Chain, Solana, TON, and Base", [`${epusdt}/guide/intro`]),
      addresses: cell("No; orders share your receiving addresses, told apart by amount", [`${epusdtSource}/src/model/service/order_service.go`]),
      refunds: cell(NOT_STATED, [`${epusdt}/api/payment`]),
      merchants: cell("Several merchant keys, which share one list of receiving addresses", [`${epusdt}/guide/faq`, `${epusdtSource}/src/model/data/wallet_address_data.go`]),
      dashboard: cell("Admin panel; checkout for shops that expect the EPay interface", [`${epusdt}/guide/intro`, `${epusdt}/guide/integration/epay`]),
      run: cell("A server with Docker Compose; the chain scanner is built in and includes public nodes", [`${epusdt}/guide/installation/docker`, `${epusdt}/guide/faq`]),
      api: cell("HTTP API with hosted checkout; callbacks signed with HMAC-SHA256", [`${epusdt}/api/payment`]),
      attestation: cell(NOT_STATED, [`${epusdt}/guide/intro`]),
    },
  },
  {
    id: "bitcart", name: "Bitcart",
    cells: {
      custody: cell("“The merchant receives the coins directly to their wallet”", [bitcart]),
      keys: cell("With you; the server needs only a public key or address. On the server for a hot wallet or the paid plugin’s address pool", [`${bitcart}/bitcart-basics/walkthrough`, `${bitcart}/guides/eth-payments-plugin`]),
      selfHosted: cell("Yes, self-hosted; MIT license", [`${bitcartSource}/LICENSE`]),
      fees: cell("No transaction or processing fees; the optional ETH payments plugin is paid", [bitcart, `${bitcart}/guides/eth-payments-plugin`]),
      chains: cell("Bitcoin, Lightning, Litecoin, Bitcoin Cash, Monero, and others; ETH, BNB, POL, and TRX, with ERC-20, BEP-20, and TRC-20 tokens", [`https://github.com/bitcart/bitcart/tree/${SELF_HOSTED_RELEASES.Bitcart}/daemons`]),
      addresses: cell("No; for Bitcoin, addresses are not reused. On ETH-type chains and TRON, customers give the address they pay from, unless the paid plugin adds an address pool", [`${bitcart}/bitcart-basics/use-case`, `${bitcart}/guides/eth-payments-plugin`]),
      refunds: cell("Started from a paid invoice; the customer enters an address and you are notified", [`${bitcartSource}/CHANGELOG.md`]),
      merchants: cell("Yes; users, each with any number of stores and wallets", [`${bitcart}/bitcart-basics/walkthrough`]),
      dashboard: cell("Admin panel and a ready store; WooCommerce, Shopify, WHMCS, Odoo, and FOSSBilling", [`${bitcart}/bitcart-basics/walkthrough`, `${bitcart}/integrations/woocommerce`]),
      run: cell("A server with 1 GB of RAM and about 10 GB of disk; public nodes by default, or your own", [`${bitcart}/deployment/hardware`, `${bitcart}/guides/default-nodes-your-own-node`]),
      api: cell("REST API and Python SDK; notifications carry the invoice’s id and status, with no signature", [`${bitcart}/integrations/custom-integration`, `${bitcartSource}/api/services/ipn_sender.py`]),
      attestation: cell(NOT_STATED, [bitcart]),
    },
  },
  {
    id: "shkeeper", name: "SHKeeper",
    cells: {
      custody: cell("Payments go to wallets on your own server; automatic payout to a cold wallet if you set it", [`${shkeeper}/basics/overview.md`, `${shkeeper}/user-guide/default-wallet.md`]),
      keys: cell("On the server, created there and encrypted with your password", [`${shkeeper}/basics/overview.md`]),
      selfHosted: cell("Yes, self-hosted; GPL-3.0 license", [`${shkeeperSource}/LICENSE`]),
      fees: cell("No transaction fees", [`${shkeeperSource}/README.md`]),
      chains: cell("Bitcoin, Lightning, Litecoin, Dogecoin, Monero, XRP, Solana, TON, and EVM networks; USDT on TRON, Ethereum, BNB Chain, and others", [`${shkeeperSource}/README.md`]),
      addresses: cell("Yes, by keeping one large invoice open for each customer and coin", [`${shkeeperSource}/README.md`]),
      refunds: cell("Not automated; you send funds back yourself", [`${shkeeper}/faqs/index.md`]),
      merchants: cell("Not stated; one wallet for each coin and one API key for all", [`${shkeeper}/user-guide/default-wallet.md`]),
      dashboard: cell("Dashboard; modules for WooCommerce, WHMCS, OpenCart, and PrestaShop", [`${shkeeper}/faqs/index.md`, `${shkeeper}/developer-guide/sdks.md`]),
      run: cell("Kubernetes with Helm on 8 cores, 8 GB of RAM, and 100 GB of disk for BTC, LTC, DOGE, and XMR; your own nodes or remote ones", [`${shkeeper}/faqs/docker_deployment.md`, `${shkeeper}/getting-started/requirements.md`]),
      api: cell("REST API, no official SDKs; webhooks signed with HMAC-SHA256", [`${shkeeper}/developer-guide/sdks.md`, `${shkeeperSource}/README.md`]),
      attestation: cell(NOT_STATED, [`${shkeeper}/basics/overview.md`]),
    },
  },
];

const hosted: Vendor<HostedKey>[] = [
  {
    id: "stripe", name: "Stripe", detail: "Stablecoin payments",
    cells: {
      custody: cell("Settles to your Stripe balance in local currency", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
      selfHosted: cell("No (hosted)", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
      fees: cell("1.5% per transaction (US pricing page)", ["https://stripe.com/pricing"]),
      chains: cell("USDC (Tempo, Ethereum, Solana, Polygon, Base); USDP, USDG US-only", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
      speed: cell("Payout timing “varies by network”", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
      refunds: cell("Full and partial; returned as stablecoins to original wallet", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
      api: cell("Stripe API, Checkout, Elements, Billing, Connect", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
      onboarding: cell("Stripe account; US (EU, HK, MX, CH in private preview)", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
      payoutToOwnWallet: cell("No; settles in fiat to your Stripe balance", ["https://docs.stripe.com/crypto/stablecoin-payments"]),
    },
  },
  {
    id: "coinbase-business", name: "Coinbase Business", detail: "Checkouts API",
    cells: {
      custody: cell("Custodial; funds credited to your Coinbase Business account", ["https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/overview"]),
      selfHosted: cell("No (hosted)", ["https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/overview"]),
      fees: cell("Fee on processed volume; rate shown when creating a Payment Link", ["https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/overview"]),
      chains: cell("USDC on Ethereum, Base, Polygon, Optimism, Arbitrum, and Solana; USDT on Ethereum", ["https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/migrate-from-commerce/faq"]),
      speed: cell("Real-time payment notifications, settlement time unspecified", ["https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/overview"], "partially"),
      refunds: cell("Full or partial refunds via API, with fiat or USDC amounts", ["https://docs.cdp.coinbase.com/api-reference/business-api/rest-api/checkouts-spec.yaml"]),
      api: cell("REST Checkouts API, webhooks, JWT auth", ["https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/overview"]),
      onboarding: cell("Coinbase Business account required", ["https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/overview"]),
      payoutToOwnWallet: cell("Send crypto to a blockchain address", ["https://docs.cdp.coinbase.com/coinbase-business/transfer-apis/send-crypto"]),
    },
  },
  {
    id: "nowpayments", name: "NOWPayments",
    cells: {
      custody: cell("Direct to merchant wallet by default; optional custody", ["https://nowpayments.io/blog/how-secure-is-the-nowpayments-custodial-solution"]),
      selfHosted: cell("No (hosted)", ["https://nowpayments.io/api"]),
      fees: cell("1% service fee", ["https://nowpayments.io/pricing"], "partially"),
      chains: cell("350+ currencies", ["https://nowpayments.io/pricing"]),
      speed: cell("“5 min” average transaction time", ["https://nowpayments.io/pricing"]),
      refunds: cell("Merchant sends refund from own wallet", ["https://nowpayments.io/help/payments/common/refund-policy"]),
      api: cell("API with IPN callbacks, sandbox, e-commerce plugins", ["https://nowpayments.io/api"]),
      onboarding: cell("KYC/AML checks may be requested; vendor says “extremely rare”", ["https://nowpayments.io/help/security/kyc-aml/why-the-kyc-aml"], "partially"),
      payoutToOwnWallet: cell("Yes in default mode; funds sent to your wallet", ["https://nowpayments.io/help/payments/common/refund-policy"]),
    },
  },
  {
    id: "moonpay-commerce", name: "MoonPay Commerce", detail: "Formerly Helio",
    cells: {
      custody: cell("“Does not custody funds”; payments go to merchant wallets", ["https://docs.hel.io/docs/faq"]),
      selfHosted: cell("No (hosted)", ["https://docs.hel.io/llms.txt"]),
      fees: cell("2% standard; 1% with HelioX; custom high-volume pricing", ["https://docs.hel.io/docs/pricing-fees"]),
      chains: cell("USDC, SOL, ETH, BTC and more; Solana, EVM, Bitcoin", ["https://docs.hel.io/docs/faq"]),
      speed: cell("Vendor states merchants are paid “instantly”", ["https://docs.hel.io/docs/faq"]),
      refunds: cell("Merchant issues refunds via dashboard", ["https://docs.hel.io/docs/verification"], "partially"),
      api: cell("REST API, @heliofi SDKs, signed webhooks, checkout widget", ["https://docs.hel.io/llms.txt"]),
      onboarding: cell("Creator and business verification via Sumsub", ["https://docs.hel.io/docs/verification"], "partially"),
      payoutToOwnWallet: cell("Yes, paid directly to merchant wallets", ["https://docs.hel.io/docs/faq"]),
    },
  },
];

// Phala Pay facts: README.md; docs/overview.md; docs/architecture.md §§1, 8; docs/integration.md; docs/integration-reference.md.
const repo = "https://github.com/Phala-Network/phala-pay";
// The docs as this site renders them (/docs); the specification, which it does not, on GitHub.
const overview = "https://pay.phala.com/docs/overview";
const selfHosting = "https://pay.phala.com/docs/self-hosting";
const networks = `${selfHosting}#adding-another-evm-network`;
const architecture = `${repo}/blob/main/docs/architecture.md`;
const integration = "https://pay.phala.com/docs/integration";
const readme = `${repo}/blob/main/README.md`;
export const phalaPay: Vendor<SelfHostedKey | HostedKey> = {
  id: "phala-pay", name: "Phala Pay",
  cells: {
    custody: cell("Non-custodial; contracts can only pay your treasury", [overview]),
    keys: cell("With you; the server holds no key to your funds", [overview]),
    selfHosted: cell("Yes, Apache-2.0, on Phala Cloud", [readme]),
    fees: cell("No per-payment fee; you pay the gas of sweeps and refunds", [architecture]),
    chains: cell("Live on Ethereum and Base; your instance can add OP Mainnet, Arbitrum, Polygon, BNB Chain, Avalanche, and others listed", [networks]),
    addresses: cell("Yes, one for each customer, the same on every network where your treasury is the same", [integration]),
    speed: cell("Wallet checkout ~7 s (Base), ~30 s (Ethereum); plain transfer ~5 min plus confirmation, up to ~70 min if the address is idle", [readme]),
    refunds: cell("From your wallet or Safe; verified on-chain; webhook updates ledger", [integration]),
    merchants: cell("Yes; an account for each, with its own keys, treasury, and webhooks", [selfHosting]),
    dashboard: cell("No dashboard and no shop plugins; the API and SDKs", [readme]),
    run: cell("A confidential VM on Phala Cloud, two RPC providers for each chain, and storage for backups", [selfHosting]),
    api: cell("Stripe-style REST; JS (browser, React, server) and Python SDKs; webhooks signed with Ed25519", [readme]),
    attestation: cell("Intel TDX attestation; webhook key pinned from it", [integration]),
    onboarding: cell("You create accounts, for one merchant or many, and own compliance; payers screened against verified OFAC SDN snapshots and operator supplements", [overview]),
    payoutToOwnWallet: cell("Yes, the only destination of a deposit address; you sweep", [integration]),
  },
};

const LABELS = { custody: "Custody", selfHosted: "Self-hosting / open source", fees: "Fees", chains: "Chains / tokens", refunds: "Refunds", api: "API and webhooks" };
const row = (key: SharedKey): Dimension<SharedKey> => ({ key, label: LABELS[key] });

/** The two comparisons, each beside Phala Pay: software you run yourself, as it is, then hosted services. */
export const SELF_HOSTED: { vendors: Vendor<SelfHostedKey>[]; dimensions: Dimension<SelfHostedKey>[] } = {
  vendors: selfHosted,
  dimensions: [
    row("custody"),
    { key: "keys", label: "Private keys" },
    row("chains"),
    { key: "addresses", label: "Reusable address per customer" },
    row("refunds"),
    { key: "merchants", label: "Several merchants on one instance" },
    { key: "dashboard", label: "Dashboard and shop plugins" },
    row("api"),
    { key: "run", label: "What you run" },
    { key: "attestation", label: "Remote attestation" },
    row("fees"),
    row("selfHosted"),
  ],
};
export const HOSTED: { vendors: Vendor<HostedKey>[]; dimensions: Dimension<HostedKey>[] } = {
  vendors: hosted,
  dimensions: [
    row("custody"),
    { key: "payoutToOwnWallet", label: "Payout to your own wallet" },
    row("fees"),
    row("chains"),
    { key: "speed", label: "Credit / settlement speed" },
    row("refunds"),
    row("api"),
    { key: "onboarding", label: "KYC / merchant onboarding" },
    row("selfHosted"),
  ],
};

export const FIT = [
  { title: "BTCPay Server", text: "For Bitcoin and Lightning. It is free on a server of your own, with a dashboard, built-in refunds, and plugins for WooCommerce, Shopify, PrestaShop, and Magento." },
  { title: "EPUSDT, Bitcart, SHKeeper", text: "For USDT on TRON and for chains outside EVM. Each has an admin panel. EPUSDT and Bitcart run on one small server with public nodes; Bitcart and SHKeeper also take Bitcoin and have shop plugins." },
  { title: "Hosted services", text: "Nothing to run; a fee per payment; they onboard you. They operate the payment infrastructure for you; settlement and payout options vary by provider." },
  { title: "Phala Pay", text: "For ERC-20 tokens on Ethereum, Base, and other EVM networks, in a product that calls an API. Each customer keeps an address that can only pay your treasury, and attestation shows which code runs. You pay for a Phala Cloud instance and run two RPC providers and backups. There is no TRON, Bitcoin, fiat settlement, dashboard, or shop plugin, and you own compliance." },
];

const titles: Record<string, string> = {
  "https://docs.stripe.com/crypto/stablecoin-payments": "Stablecoin payments",
  "https://stripe.com/pricing": "Pricing & fees",
  "https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/overview": "Welcome to Checkout APIs",
  "https://docs.cdp.coinbase.com/coinbase-business/checkout-apis/migrate-from-commerce/faq": "Checkout APIs: FAQ & resources",
  "https://docs.cdp.coinbase.com/coinbase-business/transfer-apis/send-crypto": "Send Crypto",
  "https://docs.cdp.coinbase.com/api-reference/business-api/rest-api/checkouts-spec.yaml": "Checkouts API specification (OpenAPI)",
  "https://nowpayments.io/blog/how-secure-is-the-nowpayments-custodial-solution": "How secure is the NOWPayments custodial solution?",
  "https://nowpayments.io/api": "Payments API",
  "https://nowpayments.io/pricing": "Pricing on crypto payments",
  "https://nowpayments.io/help/payments/common/refund-policy": "Refund policy",
  "https://nowpayments.io/help/security/kyc-aml/why-the-kyc-aml": "Why use KYC/AML to accept crypto?",
  "https://docs.hel.io/docs/faq": "FAQ",
  "https://docs.hel.io/llms.txt": "Documentation index (llms.txt)",
  "https://docs.hel.io/docs/pricing-fees": "Fees",
  "https://docs.hel.io/docs/verification": "Verification",
  [`${btcpay}/FAQ/General/`]: "General FAQ",
  [`${btcpay}/FAQ/Altcoin/`]: "Altcoins FAQ",
  [`${btcpay}/FAQ/Deployment/`]: "Deployment FAQ",
  [`${btcpay}/Refund/`]: "Refunds",
  [`${btcpay}/Dashboard/`]: "Dashboard",
  [`${btcpay}/UseCase/`]: "Who can use BTCPay Server?",
  [`${btcpay}/API/Greenfield/v1/`]: "Greenfield API (v1)",
  [`${btcpay}/Development/ecommerce-integration-guide/`]: "eCommerce Integration Guide",
  [`${epusdt}/guide/intro`]: "EPUSDT: networks and tokens",
  [`${epusdt}/guide/faq`]: "EPUSDT: FAQ",
  [`${epusdt}/guide/installation/docker`]: "EPUSDT: Docker Compose",
  [`${epusdt}/guide/integration/epay`]: "EPUSDT: EPay checkout",
  [`${epusdt}/api/payment`]: "EPUSDT: payment API",
  [`${epusdtSource}/LICENSE`]: "EPUSDT: license",
  [`${epusdtSource}/src/controller/admin/wallet_controller.go`]: "EPUSDT: wallet_controller.go",
  [`${epusdtSource}/src/model/service/order_service.go`]: "EPUSDT: order_service.go",
  [`${epusdtSource}/src/model/data/wallet_address_data.go`]: "EPUSDT: wallet_address_data.go",
  [bitcart]: "Bitcart: documentation",
  [`${bitcart}/bitcart-basics/walkthrough`]: "Bitcart: walkthrough",
  [`${bitcart}/deployment/hardware`]: "Bitcart: hardware",
  [`${bitcart}/guides/default-nodes-your-own-node`]: "Bitcart: default nodes",
  [`${bitcart}/guides/eth-payments-plugin`]: "Bitcart: ETH payments plugin",
  [`${bitcart}/integrations/custom-integration`]: "Bitcart: custom integration",
  [`${bitcart}/integrations/woocommerce`]: "Bitcart: integrations",
  [`${bitcartSource}/LICENSE`]: "Bitcart: license",
  [`${bitcartSource}/CHANGELOG.md`]: "Bitcart: release notes",
  [`https://github.com/bitcart/bitcart/tree/${SELF_HOSTED_RELEASES.Bitcart}/daemons`]: "Bitcart: coin daemons",
  [`${bitcart}/bitcart-basics/use-case`]: "Bitcart: use cases",
  [`${bitcartSource}/api/services/ipn_sender.py`]: "Bitcart: ipn_sender.py",
  [`${shkeeperSource}/README.md`]: "SHKeeper: README",
  [`${shkeeperSource}/LICENSE`]: "SHKeeper: license",
  [`${shkeeper}/basics/overview.md`]: "SHKeeper: overview",
  [`${shkeeper}/faqs/index.md`]: "SHKeeper: FAQ",
  [`${shkeeper}/faqs/docker_deployment.md`]: "SHKeeper: Docker and Kubernetes",
  [`${shkeeper}/developer-guide/sdks.md`]: "SHKeeper: SDKs and plugins",
  [`${shkeeper}/user-guide/default-wallet.md`]: "SHKeeper: default wallet",
  [`${shkeeper}/getting-started/requirements.md`]: "SHKeeper: server requirements",
  [readme]: "README",
  [overview]: "How it works",
  [selfHosting]: "Self-hosting guide",
  [networks]: "Adding another EVM network",
  [architecture]: "Architecture",
  [integration]: "Integration guide",
};
/** The sources in the order the page cites them: down each table's rows, across its products. */
function cited<K extends string>({ vendors, dimensions }: { vendors: Vendor<K>[]; dimensions: Dimension<K>[] }, phala: Vendor<K>): readonly string[] {
  return dimensions.flatMap(({ key }) => [phala, ...vendors].flatMap(({ cells }) => cells[key].sources));
}
export const sources = [...new Set([...cited(SELF_HOSTED, phalaPay), ...cited(HOSTED, phalaPay)])].map((url) => {
  const title = titles[url];
  if (title === undefined) throw new Error(`Comparison source without a title: ${url}`);
  return { url, title, host: new URL(url).host };
});

function named<K extends string>(vendors: Vendor<K>[], id: string): Vendor<K> {
  const found = vendors.find((candidate) => candidate.id === id);
  if (found === undefined) throw new Error(`Unknown comparison vendor: ${id}`);
  return found;
}
// The home page's summary: Phala Pay beside two self-hosted projects and a hosted service, on four
// of the dimensions both tables have, with their values exactly as stated there.
const teaser: Vendor<SharedKey>[] = [named(selfHosted, "btcpay"), named(selfHosted, "epusdt"), named(hosted, "stripe")];
export const TEASER = {
  vendors: teaser,
  dimensions: [row("custody"), row("fees"), row("selfHosted"), row("chains")],
};
export const TEASER_OTHERS = [...selfHosted, ...hosted].filter(({ id }) => !teaser.some((shown) => shown.id === id)).map(({ name }) => name);

export const COMPARE_TITLE = "Crypto payment gateways compared | Phala Pay";
export const COMPARE_LEAD = "Phala Pay beside four projects you host yourself and four hosted services, each as its own documentation or code states it, with a source for every value.";
export const COMPARE_DESCRIPTION = "How Phala Pay compares with BTCPay Server, EPUSDT, Bitcart, and SHKeeper, and with Stripe, Coinbase Business, NOWPayments, and MoonPay Commerce.";
export const COMPARE_KEYWORDS = "crypto payment gateway comparison, self-hosted crypto payments, BTCPay Server, EPUSDT, GM Pay, Bitcart, SHKeeper, Stripe stablecoin payments, Coinbase Business, NOWPayments, MoonPay Commerce";
export const NOT_STATED_NOTE = `“Not stated” means that the project’s documentation does not say. Read at ${new Intl.ListFormat("en", { type: "conjunction" }).format(SELF_HOSTED_CHECKED)}.`;
export const PARTIAL_NOTE = "Values marked “(partial)” are only partly stated by the vendor; see their source.";

/** The comparison as markdown (`/compare.md`), for coding agents: the page's tables, notes, and sources. */
export function compareMarkdown(): string {
  const table = <K extends string>({ vendors, dimensions }: { vendors: Vendor<K>[]; dimensions: Dimension<K>[] }, phala: Vendor<K>) => {
    const all = [phala, ...vendors];
    const value = ({ text, sources: urls, status }: Cell) =>
      `${text}${status === "partially" ? " (partial)" : ""} ${urls.map((url) => `[${sources.findIndex((source) => source.url === url) + 1}]`).join("")}`;
    return [
      ["", ...all.map(({ name, detail }) => detail === undefined ? name : `${name} (${detail})`)],
      ["---", ...all.map(() => "---")],
      ...dimensions.map(({ key, label }) => [label, ...all.map(({ cells }) => value(cells[key]))]),
    ].map((cells) => `| ${cells.join(" | ")} |`).join("\n");
  };
  return `# How Phala Pay compares

${COMPARE_LEAD} Last checked ${COMPARE_ACCESSED}.

## Self-hosted software

${table(SELF_HOSTED, phalaPay)}

${NOT_STATED_NOTE}

## Hosted services

${table(HOSTED, phalaPay)}

${PARTIAL_NOTE}

## Where each fits

${FIT.map(({ title, text }) => `- **${title}.** ${text}`).join("\n")}

## Sources

${sources.map(({ url, title }, index) => `${index + 1}. [${title}](${url})`).join("\n")}
`;
}
