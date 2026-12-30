// The documentation the site renders at /docs, from the repository's own markdown (the source of
// truth; nothing is copied): each page's file, its path on the site, its place in the docs'
// navigation, and its title and description in search results (its heading is the markdown's own). Only the pages written for merchants and operators are
// here (docs/README.md groups them by reader); the specification, design notes, and plans stay
// on GitHub, where the rendered pages link.
export interface DocEntry { slug: string; file: string; label: string; title: string; description: string }
export interface DocSection { title: string; pages: DocEntry[] }

export const DOC_SECTIONS: DocSection[] = [
  {
    title: "Get started",
    pages: [
      { slug: "", file: "docs/README.md", label: "Documentation",
        title: "Phala Pay documentation: self-hosted crypto payments",
        description: "Phala Pay’s documentation: deploy your own instance, add checkout and the webhook to your app, go live, and every guide, SDK, and setting." },
      { slug: "quickstart", file: "docs/quickstart.md", label: "Quickstart",
        title: "Accept USDC and USDT payments: quickstart | Phala Pay",
        description: "Accept USDC and USDT in five steps: deploy your own instance, set up your treasury, add checkout and the webhook, credit a test payment, go live." },
      { slug: "overview", file: "docs/overview.md", label: "How Phala Pay works",
        title: "How Phala Pay works: non-custodial crypto payments",
        description: "Phala Pay’s model: reusable customer deposit addresses that pay only your treasury, the payment lifecycle, and who owns what." },
    ],
  },
  {
    title: "Self-host",
    pages: [
      { slug: "self-hosting", file: "docs/self-hosting.md", label: "Self-hosting guide",
        title: "Self-host a crypto payment gateway: guide | Phala Pay",
        description: "Self-host Phala Pay: the steps, in order, from an environment repository and a verified release to a credited test deposit and going live." },
      { slug: "deployment", file: "deploy/README.md", label: "Deployment reference",
        title: "Crypto payment gateway deployment reference | Phala Pay",
        description: "Deploying and running a Phala Pay instance: releases, sealed secrets, attested settings, RPC providers, domains, monitoring, and onboarding." },
      { slug: "configuration", file: "docs/configuration.md", label: "Service configuration",
        title: "Payment service configuration and flags | Phala Pay",
        description: "Phala Pay’s service configuration: the topup commands, the configuration file, flags, and environment variables." },
    ],
  },
  {
    title: "Integrate",
    pages: [
      { slug: "integration", file: "docs/integration.md", label: "Integration guide",
        title: "Crypto payments API integration guide | Phala Pay",
        description: "Integrate Phala Pay: set up, take a payment, give customers deposit addresses, fulfill from signed webhooks, sweep, refund, test, and go live." },
      { slug: "integration-reference", file: "docs/integration-reference.md", label: "Integration reference",
        title: "Crypto payment webhooks, timing and limits | Phala Pay",
        description: "Phala Pay’s integration reference: payment outcomes, timing, limits, payment settings, events, webhook delivery, idempotency, and versioning." },
      { slug: "receipts", file: "docs/receipts.md", label: "Receipts with Stripe",
        title: "Crypto payments as paid Stripe invoices | Phala Pay",
        description: "Record Phala Pay’s credited deposits as paid Stripe invoices, and refunds and reversals as credit notes, in Node or Python." },
      { slug: "sdk/js", file: "sdk/js/README.md", label: "@phala/pay",
        title: "JavaScript crypto checkout, @phala/pay | Phala Pay",
        description: "@phala/pay, the framework-free JavaScript checkout core for the browser: render a quote’s checkout or a deposit address, and follow its payments." },
      { slug: "sdk/react", file: "sdk/js-react/README.md", label: "@phala/pay-react",
        title: "React crypto checkout, @phala/pay-react | Phala Pay",
        description: "@phala/pay-react: React checkout and deposit-address components, hooks, icons, and styles for Phala Pay." },
      { slug: "sdk/server", file: "sdk/js-server/README.md", label: "@phala/pay-server",
        title: "Node.js crypto payments SDK, @phala/pay-server | Phala Pay",
        description: "@phala/pay-server, the Node.js client for Phala Pay’s API: quotes, deposit addresses, refunds, sweeps, and webhook verification, with types." },
      { slug: "sdk/python", file: "sdk/python/README.md", label: "phala-pay (Python)",
        title: "Python crypto payments SDK, phala-pay | Phala Pay",
        description: "phala-pay, the Python client for Phala Pay’s API: quotes, deposit addresses, refunds, sweeps, and webhook verification." },
      { slug: "sandbox", file: "deploy/sandbox/README.md", label: "Local sandbox",
        title: "Test crypto payments locally: sandbox | Phala Pay",
        description: "Phala Pay’s local sandbox: build your app against a stack on your own machine, and script late, under, over, rejected, and refused payments." },
    ],
  },
  {
    title: "Reference",
    pages: [
      { slug: "changelog", file: "CHANGELOG.md", label: "Changelog",
        title: "Changelog: API and SDK releases | Phala Pay",
        description: "Phala Pay’s releases: each version’s changes to the HTTP API, webhooks, and SDKs." },
    ],
  },
];

export const DOCS: DocEntry[] = DOC_SECTIONS.flatMap(({ pages }) => pages);

/** A doc's path on the site: `/docs` for the index, else `/docs/<slug>`. */
export function docPath(slug: string): string {
  return slug === "" ? "/docs" : `/docs/${slug}`;
}
