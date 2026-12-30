// The "Onboard your agent" button's line, and the guide it points to, served as /get-started.md
// (scripts/prerender.ts). The guide follows docs/quickstart.md; its commands are the docs' own.
const SITE = "https://pay.phala.com";

/** What the button copies: read by the visitor's coding agent, in their own project. */
export const AGENT_PROMPT = `Read ${SITE}/get-started.md and help me set up Phala Pay, self-hosted crypto payments, for this project.`;

/** The guide for the release `version` (without its `v`). */
export function agentGuide(version: string): string {
  return `# Set up Phala Pay

Phala Pay is open-source, self-hosted software that takes payments in ERC-20 tokens on Ethereum, Base, and other EVM networks.
The user runs their own instance on their own Phala Cloud workspace; their app calls its API and credits customers from signed webhooks.
Each deposit address can only pay the user's own treasury, and there is no per-payment fee.

You are a coding agent helping the user do this in their project, in five steps. This guide is for release v${version}.

## Rules

- Change nothing in the project until the user has agreed to your plan.
- Test mode first. Live mode only in step 5, and only by the user.
- Never ask for a secret key, seed phrase, or private key in chat, and never print one. The user types secrets at a tool's own prompt, or into a file that git ignores. Check only that a value is there; do not show it.
- The user signs the treasury message with their own wallet or Safe.
- Steps marked HUMAN-ONLY, here and in the docs (deploying, keys, DNS, live mode), are the user's. Prepare the command and explain it; the user runs it in their own terminal.
- Credit a customer only from a webhook whose signature the SDK has verified, once per event. Never credit from what the browser reports.

## Before you start

Read the project first, then ask only for what it does not show:

1. **Stack**: the server's language (there are SDKs for Node.js and Python; anything else uses the HTTP API) and whether the page uses React.
2. **Chain and token** to accept in the end. Testing uses test USDC on Sepolia.
3. **Domain** for the instance's API, such as \`pay-api.example.com\`. Without one the user can try a quick start, which has test routes only and no upgrades.

Then show the user a short plan of the five steps and what you will change, and wait for their agreement.

## 1. Deploy the instance (HUMAN-ONLY)

Check that the machine has what the deploy needs: [what you need](${SITE}/docs/quickstart.md#what-you-need). Give the user this command to run. It asks for its settings and secrets itself:

\`\`\`sh
curl -fsSL ${SITE}/deploy.sh | bash
\`\`\`

- **Check**: it ends with \`Phala Pay v… is provisioned.\`, a CVM id, an app id, and a URL. Use the version it prints wherever this guide says ${version}.
- **Stop** until the user has created the DNS records it lists, finished the first upgrade on their own domain, and verified the attestation. \`curl -fsS https://<domain>/healthz\` must succeed.
- Details: [self-hosting guide](${SITE}/docs/self-hosting.md#one-command-deploy)

## 2. Set up the account and treasury (HUMAN-ONLY)

The user [creates their first account](${SITE}/docs/self-hosting.md#6-onboard-your-first-account) with the admin key and keeps the test key it returns. Make sure git ignores \`.env\` and \`.phala-pay/\`, fill in the values below that are not secret, and give the user the command to run in the project:

\`\`\`sh
uvx phala-pay@${version} setup --api-base https://<domain> --app-id <app id> --compose-hash <compose hash> \\
  --treasury 11155111:<treasury address> --accept 11155111:usdc
\`\`\`

- The user pastes the key at the hidden prompt and signs the message with the treasury. If they sign later, they run the same command again with \`--signature 11155111:<signature>\`.
- **Check**: it exits with 0, and \`.env\` has \`PHALA_PAY_API_KEY\` and \`PHALA_PAY_PINS\`. Exit code 2 means that it waits for a person; it says for what.
- **Stop** until it has exited with 0.
- For more products, brands, teams, or merchants: [serve multiple merchants](${SITE}/docs/self-hosting.md#serve-multiple-merchants)

## 3. Add checkout and the webhook

Install the SDKs at the instance's version:

\`\`\`sh
# a Node.js server
npm install @phala/pay-server@${version}
# or a Python server
uv add phala-pay==${version}
# a React page
npm install @phala/pay@${version} @phala/pay-react@${version} viem react react-dom
\`\`\`

Adapt the [quickstart's server and checkout](${SITE}/docs/quickstart.md#3-add-checkout-and-the-webhook) to the project: a route that creates a quote, a webhook route that verifies the raw body, and the checkout on the page. Its ledger is in memory: write the project's with a [durable one](${SITE}/docs/integration.md#fulfill).

- **Check**: the project's own build and tests pass, and the server starts with \`.env\` loaded.

## 4. Credit a test payment

With the server running, create a quote through the project's own route, then credit it without coins:

\`\`\`sh
uvx phala-pay@${version} trigger deposit.credited --quote <quote id> --check --forward-to http://localhost:3000/webhooks/phala-pay
\`\`\`

- **Check**: the command passes, and the customer is credited exactly once. \`--check\` also sends a repeat and two forgeries, which must change nothing.
- To credit a real payment of test tokens, run \`uvx phala-pay@${version} listen --forward-to http://localhost:3000/webhooks/phala-pay\` and let the user pay from the checkout.
- **Stop** and show the user the result.

## 5. Go live (HUMAN-ONLY)

Do not start this without being asked. Prepare the change to the instance's settings and go through the lists with the user:

- [Going live on your instance](${SITE}/docs/self-hosting.md#9-going-live): live routes, limits, and live mode
- [Go-live checklist](${SITE}/docs/integration.md#go-live-checklist): the app

## More

- [All documentation](${SITE}/docs.md), and [every page's address](${SITE}/llms.txt)
- [API reference](${SITE}/reference)
- [Security: who can do what](${SITE}/security)
- [Source and issues](https://github.com/Phala-Network/phala-pay)
`;
}
