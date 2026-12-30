// Approved copy; facts checked against README.md and docs/overview.md, architecture.md, integration.md.
export const TAGLINE = "Crypto payments, without a custodian";
export const HERO_SUBHEAD = "Phala Pay is open-source, self-hosted crypto payments software. Customers pay in USDC, USDT, and other ERC-20 tokens, and the money can only go to your treasury.";
// The hinted path's times (README.md, "Fast credit"; docs/integration.md, `typical_credit_seconds`):
// a payment from the wallet checkout, whose transaction hash reaches the service; a manual transfer
// waits for the five-minute scan, as the FAQ says.
export const CREDIT_TIMES = [{ value: "~7 s", network: "Base" }, { value: "~30 s", network: "Ethereum" }];
// README.md, "Status": RedPill is the one product with live payments. Name no other.
export const CUSTOMER = { name: "RedPill", href: "https://redpill.ai" };
export const HOME_TITLE = "Phala Pay: self-hosted, non-custodial crypto payments";
export const NOT_FOUND_TITLE = "Page not found | Phala Pay";
export const HOME_DESCRIPTION = "Self-hosted, open-source payments API for ERC-20 tokens on Ethereum, Base, and other EVM networks. Your keys, your treasury, no per-payment fee.";

/**
 * The demo's networks are testnets, as its lead and status say: known when the page is rendered, so
 * the prerendered demo shows the testnet mark and keeps the test tokens' place before the networks
 * load. A demo on mainnets sets this false with its copy.
 */
export const DEMO_TESTNET: boolean = true;
export const DEMO_TITLE = "See it work.";
export const DEMO_TAIL = "From payment to credit.";
export const DEMO_STATUS = "Test tokens on Sepolia and Base Sepolia";
export const DEMO_LEAD = "Mint test tokens, pay as a customer, and watch the merchant’s backend follow the payment.";

// Where a payment goes, as docs/overview.md ("Payment lifecycle") and docs/integration.md
// describe it.
export const MONEY = {
  title: "Money moves one way.",
  tail: "To your treasury.",
  lead: "Each deposit address is a contract with one destination: your treasury when the address was made. No one can redirect it afterwards, not even the operator.",
};
export const PAYMENT_STEPS = [
  { title: "Quote", text: "Your server asks for a price in dollars. The customer gets an exact token amount and a countdown." },
  { title: "Pay", text: "The customer pays from a wallet, by QR code, or with a plain transfer to their address." },
  { title: "Credit", text: "Two RPC providers must agree on the payment. Then a signed webhook tells your server what to credit." },
  { title: "Sweep", text: "You move the funds to your treasury when you choose, from your own wallet or Safe." },
];

/** Each feature's picture, by its name in src/pictures/features.tsx. */
export type FeaturePicture = "checkout" | "address" | "price" | "events" | "merchants" | "attestation";
// Facts: README.md, "Features"; docs/overview.md; docs/integration.md; docs/integration-reference.md.
export const DEVELOPERS = {
  title: "Three pieces of code.",
  tail: "Server, page,\u00a0webhook.",
  lead: "Built for products that sell credits: AI APIs, cloud, compute. If you have used Stripe, you know the shape: test and live modes, idempotency keys, restricted keys, and events.",
};
export const FEATURES: { picture: FeaturePicture; title: string; text: string; href: string; link: string }[] = [
  { picture: "checkout", title: "A checkout inside your page", text: "React components, or a small client for any framework. They take your theme and show live status until the payment is credited.", href: "/docs/sdk/react", link: "React components" },
  { picture: "address", title: "One address per customer", text: "Customers save it and pay whenever they like, within your limits. It stays the same on every network where your treasury is the same.", href: "/docs/integration#15-deposit-addresses", link: "Deposit addresses" },
  { picture: "price", title: "A price that holds", text: "The dollar price is locked while the customer pays. Late payments, or amounts outside the tolerance, are credited at the market rate, within your limits.", href: "/docs/integration-reference#quotes", link: "Quote rules" },
  { picture: "events", title: "Events your ledger can trust", text: "Signed with your account’s own key and retried until your server answers 2xx, while the endpoint is enabled. Refunds are verified on chain, and if a reorg replaces a payment, an event takes the credit back.", href: "/docs/integration#2-webhooks-and-fulfillment", link: "Webhooks and fulfillment" },
  { picture: "merchants", title: "Serve many merchants", text: "One instance holds an account for each product, brand, team, or merchant you serve, with its own keys, treasury, payment settings, webhooks, and limits. Each account’s payments can only go to its own treasury.", href: "/docs/self-hosting#serve-multiple-merchants", link: "Serve multiple merchants" },
  { picture: "attestation", title: "Check what is running", text: "Attestation shows which code holds your webhook key when you ask. Ask again after each upgrade.", href: "/security#attestation", link: "How attestation works" },
];
export const SDKS = [
  { name: "@phala/pay-react", use: "React checkout", href: "/docs/sdk/react" },
  { name: "@phala/pay", use: "Browser client, any framework", href: "/docs/sdk/js" },
  { name: "@phala/pay-server", use: "Node.js, Bun, and Deno", href: "/docs/sdk/server" },
  { name: "phala-pay", use: "Python", href: "/docs/sdk/python" },
];

export const CLOSING_TITLE = "Run your own payments.";
export const CLOSING_TAIL = "Start with one command."
export const CLOSING_LEAD = "It gives you a payments API of your own, in your Phala Cloud workspace, with your own admin key.";
// docs/quickstart.md, whose sections these are.
export const STEPS = [
  { title: "Deploy your instance", href: "/docs/quickstart#1-deploy-your-instance" },
  { title: "Set up your account and treasury", href: "/docs/quickstart#2-set-up-your-account-and-treasury" },
  { title: "Add checkout and the webhook", href: "/docs/quickstart#3-add-checkout-and-the-webhook" },
  { title: "Credit a test payment", href: "/docs/quickstart#4-credit-a-test-payment" },
  { title: "Go live", href: "/docs/quickstart#5-go-live" },
];

export const FAQ = [
  { question: "What does Phala Pay cost?", answer: "The software is free and open source (Apache-2.0; the deposit address contracts are MIT) and takes no fee per payment. You pay for your Phala Cloud instance, two RPC providers per chain, backup storage, and the gas when you sweep. Payers pay their own network fees." },
  { question: "Who holds the money?", answer: "You do. Each deposit address is a contract that can only pay the treasury it was made for, a wallet or Safe that signed to prove control. Phala Pay holds no keys to your funds and sends no transactions." },
  { question: "Which chains and tokens are supported?", answer: "ERC-20 tokens. Phala’s own instance is live on Ethereum and Base, and yours can use any of the listed EVM networks: each needs a finalized block tag, two RPC providers, a price source for each token, and the deposit contracts deployed there. OP Mainnet credits after three confirmations by default, before finality; the other listed networks credit once the block is final. Tokens can be stablecoins such as USDC and USDT, or volatile tokens priced on-chain, such as PHA via TWAP. Each customer can reuse their deposit address. A quote locks a USD price for the first payment in its window that matches its amount, within a small tolerance. Other transfers within the limits use the market price at confirmation; one below the minimum or above the maximum is not credited. A live (production) route needs commercially licensed price sources. USDC and USDT have commercially licensed price sources; other tokens depend on theirs. The live demo uses test PHA, USDC and USDT on Sepolia, and only test USDC on Base Sepolia." },
  { question: "How fast is a payment credited?", answer: "At the default confirmations, a payment from the wallet checkout is credited in about 7 seconds on Base and 30 seconds on Ethereum. A plain transfer takes about five minutes plus confirmation, or up to about 70 minutes at an address that has been idle for a while. Every credit is then watched to finality (about 15 minutes on Ethereum); if a reorg replaces it, you receive a deposit.reversed event." },
  { question: "How do refunds work?", answer: "You declare the refund through the API, pay it from your treasury wallet or Safe, and submit the transaction hash. Phala Pay verifies the transfer on-chain at finality and sends deposit.refunded so your ledger stays correct." },
  { question: "Is there a hosted version?", answer: "No. You run your own instance on your own Phala Cloud workspace, with your keys and your treasury. Phala runs an instance only for its own products." },
  { question: "Can one instance serve several merchants?", answer: "Yes. You create an account for each product, brand, team, or merchant through the admin API; there is no signup or dashboard. Each has its own keys, treasury, payment settings, webhooks, and limits. A merchant on your instance trusts you as its operator, within limits: you can pause its account or issue its keys, but not redirect a deposit address it already has." },
  { question: "What is the security model?", answer: "The service runs in an Intel TDX confidential VM whose attestation you can verify. Payments are confirmed by two independent RPC providers, and payers are screened against verified OFAC SDN snapshots and operator supplements." },
  { question: "Do I need KYC or a merchant account?", answer: "Phala Pay has no signup and does not onboard you. You run the instance and decide your own compliance obligations; it screens payers against verified OFAC SDN snapshots and operator supplements and leaves KYC to you." },
];

export const HOME_KEYWORDS = "non-custodial crypto payment gateway, self-hosted crypto payments, accept USDC payments API, crypto top-up API";

// Update when landing copy changes; independent of checkout history and build time.
export const SITE_UPDATED = "2026-12-30";

// docs/self-hosting.md, "One-command deploy": the latest release, through public/_redirects.
export const DEPLOY_COMMAND = "curl -fsSL https://pay.phala.com/deploy.sh | bash";
