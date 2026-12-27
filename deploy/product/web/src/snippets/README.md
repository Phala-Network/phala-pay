# Integration snippets

The code the home page shows, imported with its syntax tokens (`?highlight`, scripts/highlight.ts)
and shown as written: the developer section's tabs, and the hero's event
(`deposit-credited.json`, fields of docs/integration-reference.md, "Events"). `Quickstart.tsx` is the
page of docs/quickstart.md, which a test compares with it. The TypeScript files are source files so that `pnpm run typecheck` compiles them against the SDK packages (`@phala/pay-server`,
`@phala/pay`, `@phala/pay-react`): a snippet that stops compiling fails the check. `your-db.d.ts`
stands for the merchant's own database, which `webhook.ts` calls. Nothing imports
them as code; they are never bundled. Their lines stay within 45 characters where they can, for a
phone; a longer line scrolls inside its window.
