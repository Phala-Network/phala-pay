// The security page's copy. Facts: docs/architecture.md §§2-4; docs/design/multi-tenant.md §8, D3,
// D10, D11; docs/integration.md; docs/integration-reference.md;
// crates/topup/src/{api_keys,treasuries,webhook_endpoints}.rs; docs/self-hosting.md §5; README.md,
// "Status"; the checks are jobs of .github/workflows (ci.yml, codeql.yml, release.yml).
export const SECURITY = {
  title: "Where a deposit can go.",
  tail: "One treasury, fixed for good.",
  lead: "A deposit address is a contract with one destination, the treasury it was made for. No one can change that later, not even the operator. This page shows what that covers and what it does not.",
};

export const STATUS = {
  title: "Releases",
  text: "The service and its SDKs are released together under one version: pin the SDK version equal to your service’s. A minor release can break the API or the SDKs; the changelog marks each such change Breaking.",
  done: [
    "All code is public: Apache-2.0, contracts MIT",
    "CodeQL and Slither check it on GitHub",
    "Releases carry signed build provenance",
  ],
};

export const PARTIES = [
  { id: "you", name: "You" },
  { id: "customer", name: "Customer" },
  { id: "operator", name: "Operator" },
  { id: "service", name: "Phala Pay" },
  { id: "host", name: "Cloud host" },
] as const;
type Party = (typeof PARTIES)[number]["id"];

export const POWERS: { action: string; who: Party[]; answer: string }[] = [
  { action: "Redirect an existing deposit address", who: [], answer: "No one. The contract has no such function." },
  { action: "Move deposits to your treasury", who: ["you", "customer", "operator", "host"], answer: "Anyone who pays the gas. Phala Pay has no key to do it with." },
  { action: "Spend from your treasury", who: ["you"], answer: "Only you. It is your wallet or Safe." },
  { action: "Set the treasury for new addresses", who: ["you", "operator"], answer: "You, or an operator who issues itself a key. An SDK that pins your treasury refuses any other." },
  { action: "Pay a refund", who: ["you"], answer: "Only you, from your own wallet or Safe." },
  { action: "Sign a credit", who: ["service"], answer: "Only the service, with a key derived inside its confidential VM." },
  { action: "Pause new quotes and addresses", who: ["you", "operator"], answer: "You or your operator. Existing addresses still accept and credit payments." },
];

export const ATTESTATION = {
  title: "Attestation.",
  tail: "Check the code, not our word.",
  lead: "The service runs in an Intel TDX confidential VM. The hardware signs a statement of what is running, and you can check it before you trust a single webhook.",
  steps: [
    { title: "Ask with a fresh number", text: "You send a random nonce, so an old answer cannot be replayed." },
    { title: "Verify the hardware’s quote", text: "The open-source dstack verifier checks Intel’s signature, the firmware level, and the OS image." },
    { title: "Compare the code", text: "The app id and the hash of its configuration must be the ones you expect." },
    { title: "Pin the webhook key", text: "The quote covers the key that signs your webhooks. From then on you accept only webhooks signed by a key you have checked." },
  ],
  limit: "Attestation proves which code runs when you ask, not that the code has no bugs. The webhook key stays the same across releases, so a pinned key alone does not tell you which release runs now: ask again after each upgrade.",
};

export const SCENARIOS = [
  {
    title: "Your own site or server is compromised",
    can: "Show customers an address that is not yours. Money sent there never reaches Phala Pay or you.",
    cannot: "Redirect money sent to a genuine deposit address, or change your treasury if the server holds only a restricted key.",
    stops: "Nothing in Phala Pay can check the page your customer sees. Guard your site and server as you would any checkout.",
  },
  {
    title: "The service is compromised",
    can: "Sign a credit that no payment backs, or answer with an address for the wrong treasury.",
    cannot: "Redirect money sent to a genuine deposit address. The service holds no key that can send a transaction.",
    stops: "The server SDK recomputes each address from the treasury you pin and refuses a mismatch. You can cap credits and check each one on your own node.",
  },
  {
    title: "The operator turns hostile",
    can: "Issue itself a key and set its own treasury for new addresses, pause your account, revoke your API keys, or shut the service down.",
    cannot: "Redirect an address you already have, or run other code without changing what attestation reports.",
    stops: "An SDK that pins your treasury refuses addresses for any other, and attestation shows a change of code. With your exported list of addresses, you can sweep them without the service.",
  },
  {
    title: "The cloud host is compromised",
    can: "Turn the machine off.",
    cannot: "Read the signing keys or change the code without changing the attested measurement.",
    stops: "Memory is encrypted by the processor, and backups are encrypted with a key derived inside the VM.",
  },
  {
    title: "Your secret API key leaks",
    can: "Request a new treasury for new addresses, or change your webhook endpoints. On a chain with no treasury yet, the first one applies at once.",
    cannot: "Redirect an existing address, or replace a live treasury in under 48 hours. Every enabled live endpoint is told of the request, and an endpoint is told of its own removal.",
    stops: "You cancel the change and roll the key. Run your servers with a restricted key, which cannot change a treasury or an endpoint.",
  },
  {
    title: "An RPC provider lies",
    can: "Delay a credit.",
    cannot: "Create one alone. Two independent providers must show the same payment.",
    stops: "Every credit is watched until it is final. If a reorg replaces the payment, you get deposit.reversed.",
  },
];
