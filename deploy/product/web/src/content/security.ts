// The security page's copy. Facts: docs/architecture.md §§2-4; docs/design/multi-tenant.md §8, D3,
// D10; docs/integration.md §§1.6-1.8, 5.3, 5.4; docs/self-hosting.md §5; README.md, "Status"; the
// checks are jobs of .github/workflows (ci.yml, codeql.yml, release.yml).
export const SECURITY = {
  title: "Who can touch the money.",
  tail: "You. No one else.",
  lead: "A deposit address is a contract with one possible destination, your treasury, fixed when the address is made. This page shows what that covers and what it does not.",
};

export const STATUS = {
  title: "Pre-1.0, not yet audited",
  text: "Phala Pay has had no third-party security audit, of its service or its contracts. Decide with that in mind how much you route through it.",
  done: [
    "All code is public, under Apache-2.0",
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
  { action: "Send a deposit anywhere but your treasury", who: [], answer: "No one. The contract has no such function." },
  { action: "Move deposits to your treasury", who: ["you", "customer", "operator", "host"], answer: "Anyone who pays the gas. Phala Pay has no key to do it with." },
  { action: "Spend from your treasury", who: ["you"], answer: "Only you. It is your wallet or Safe." },
  { action: "Change your treasury", who: ["you"], answer: "Only you, with a signature from the new one. Live changes wait 48 hours." },
  { action: "Pay a refund", who: ["you"], answer: "Only you, from your own wallet or Safe." },
  { action: "Sign a credit", who: ["service"], answer: "Only the service, with a key made inside its confidential VM." },
  { action: "Pause new payments", who: ["you", "operator"], answer: "You or your operator. Money already sent can still reach your treasury." },
];

export const ATTESTATION = {
  title: "Attestation.",
  tail: "Check the code, not our word.",
  lead: "The service runs in an Intel TDX confidential VM. The hardware signs a statement of what is running, and you can check it before you trust a single webhook.",
  steps: [
    { title: "Ask with a fresh number", text: "You send a random nonce, so an old answer cannot be replayed." },
    { title: "Verify the hardware's quote", text: "The open-source dstack verifier checks Intel's signature, the firmware level, and the OS image." },
    { title: "Compare the code", text: "The app id and the hash of its configuration must be the ones you expect." },
    { title: "Pin the webhook key", text: "The quote covers the key that signs your webhooks. From then on you accept only keys you have checked." },
  ],
  limit: "Attestation proves which code runs. It does not prove that the code has no bugs.",
};

export const SCENARIOS = [
  {
    title: "The service is compromised",
    can: "Sign a credit that no payment backs, or answer with an address for the wrong treasury.",
    cannot: "Move a deposit that has been made. The service holds no key that can send a transaction.",
    stops: "The server SDK recomputes every address from your own settings and refuses a mismatch. You can cap credits and check each one on your own node.",
  },
  {
    title: "The operator turns hostile",
    can: "Pause your account, revoke your API keys, or shut the service down.",
    cannot: "Redirect a deposit, or run other code without changing what attestation reports.",
    stops: "You pin the app and its code hash. Your list of addresses, once exported, is enough to collect every deposit without the service.",
  },
  {
    title: "The cloud host is compromised",
    can: "Turn the machine off.",
    cannot: "Read the signing keys or change the code without changing the attested measurement.",
    stops: "Memory is encrypted by the processor, and backups are encrypted with a key derived inside the VM.",
  },
  {
    title: "Your secret API key leaks",
    can: "Request a new treasury for future payments.",
    cannot: "Make it take effect in live mode for 48 hours, or hide the request: every live webhook endpoint is told.",
    stops: "You cancel the change and roll the key. Run your servers with a restricted key, which cannot change a treasury at all.",
  },
  {
    title: "An RPC provider lies",
    can: "Delay a credit.",
    cannot: "Create one alone. Two independent providers must show the same payment.",
    stops: "Every credit is watched until it is final. If a reorg replaces the payment, you get deposit.reversed.",
  },
];
