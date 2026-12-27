import type { LedgerSnapshot } from "@phala/pay-server/helpers";

/**
 * The merchant's own database, which webhook.ts imports: runs `change` in one transaction that holds
 * a lock on the deposit's row (`snapshot` is null the first time) and on its customer's `balance`,
 * then saves both and commits before it resolves.
 */
export function lockDeposit(
  id: string,
  change: (row: { snapshot: LedgerSnapshot | null; balance: number }) => void,
): Promise<void>;
