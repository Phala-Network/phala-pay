// The integration, as sdk/js-server/README.md and docs/integration.md#quickstart write it: the
// browser's <PaymentElement> offers the tokens, and when the payer submits, the server creates a
// quote (amount in US cents) for the chosen one and returns only its checkout params, which the
// element pays; the account is credited from the signed webhook. The code is src/snippets/, compiled
// by the typecheck against the SDK packages and shown as written, highlighted at build time. Only
// Vite loads this module (`?highlight`); the copy that Node scripts read stays in site.ts.
import install from "../snippets/install.sh?highlight";
import server from "../snippets/top-up.ts?highlight";
import page from "../snippets/TopUp.tsx?highlight";
import webhook from "../snippets/webhook.ts?highlight";

export const CODE = [
  { id: "server", label: "Server", file: "top-up.ts", ...server },
  { id: "page", label: "Page", file: "TopUp.tsx", ...page },
  { id: "webhook", label: "Webhook", file: "webhook.ts", ...webhook },
  { id: "install", label: "Install", file: "Terminal", ...install },
];
export const CODE_NOTE = { before: "Webhooks repeat and arrive out of order: apply the net change from ", code: "balanceDelta", after: ", commit, then answer 2xx." };
