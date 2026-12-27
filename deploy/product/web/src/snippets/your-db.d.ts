import type { LedgerSnapshot } from "@phala/pay-server/helpers";

/**
 * The merchant's own database, which webhook.ts imports: runs `change` in one transaction that holds
 * a lock on the deposit's row (created on its first delivery, `snapshot` null) and on its customer's
 * `balance`, then saves both and commits before it resolves.
 */
export function lockDeposit(
  deposit: { id: string; customer: string },
  change: (row: { snapshot: LedgerSnapshot | null; balance: number }) => void,
): Promise<void>;
