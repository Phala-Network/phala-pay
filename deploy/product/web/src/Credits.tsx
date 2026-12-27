import { ReceiptText } from "lucide-react";
import { Button } from "@/components/ui/button";
import { CodeBlock } from "@/components/ui/code-block";
import { Hash } from "@/components/ui/hash";
import { StatusBadge } from "@/components/ui/status-badge";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { cn } from "@/lib/utils";
import type { Account, DepositAddressResponse, Network, PaymentRow, Selection } from "./api.js";
import { DataItem, DataList, Empty, EmptyState, ExplorerLink, LearnMore, LoadingRows, Subsection, TABLE, TOUCH, statusTone, useMediaQuery, useShowAll } from "./common.js";
import { assetOf, networkOf } from "./chains.js";
import { day, dollars, price, signedDollars, statusLabel, time, tokenName, tokens } from "./format.js";
import { QueryState, type QueryView } from "./queryView.js";
import { unbroken } from "./text.js";

// The shown payment's row (`aria-current`): an indicator on its left edge.
const SELECTED_ROW = "aria-[current=true]:bg-muted/60 aria-[current=true]:shadow-[inset_2px_0_0_var(--foreground)]";

/**
 * Shows a payment in the timeline above; the shown one's row (marked `aria-current`) says
 * "Viewing" instead, in the button's place and at its size, as the button's selected state.
 */
function ViewButton({ selected, id, onClick }: { selected: boolean; id: string; onClick: () => void }) {
  if (selected) {
    return (
      <span className={cn("inline-flex h-8 items-center rounded-md bg-muted px-3 text-sm font-medium", TOUCH)}>
        Viewing
      </span>
    );
  }
  return (
    <Button type="button" variant="secondary" size="sm" className={TOUCH} onClick={onClick} aria-label={`View ${id}`}>
      View
    </Button>
  );
}

export function CreditsTab({
  account,
  selected,
  address: addressView,
  networks,
  onSelect,
}: {
  account: Account | null;
  selected: Selection | null;
  address: QueryView<DepositAddressResponse>;
  networks: Network[] | undefined;
  onSelect: (selection: Selection) => void;
}) {
  const address = addressView.data ?? null;
  // A table where the panel has room for its columns: on a tablet, where it takes the page's width,
  // and from xl; on a phone, and in the narrower panel beside the customer's view at lg, each
  // payment as a list item.
  const wide = useMediaQuery("(48rem <= width < 64rem), (width >= 80rem)");
  // The most recent payments and balance lines (both newest first); the rest on request.
  const recentPayments = useShowAll(account?.payments ?? [], 3);
  const recentLines = useShowAll(account?.ledger ?? [], 2);
  if (account === null) {
    return <LoadingRows />;
  }
  if (account.payments.length === 0 && account.ledger.length === 0 && address === null) {
    return (
      <EmptyState icon={ReceiptText} title="No payments yet">
        Pay in the customer view; each payment shows here with its status and credit.
      </EmptyState>
    );
  }
  const payments = recentPayments.shown.map((row) => {
    const network = networkOf(networks, row.chain_id);
    const selection: Selection = row.id.startsWith("dep_") ? { kind: "deposit", id: row.id } : { kind: "quote", id: row.id };
    return {
      row,
      symbol: (row.asset ?? "token").toUpperCase(),
      decimals: assetOf(network, row.asset)?.decimals,
      selection,
      isSelected: selected?.id === row.id || selected?.id === row.quote,
    };
  });
  return (
    <div className="flex flex-col gap-8">
      {payments.length > 0 && (
        <section aria-label="Credits" className="flex flex-col gap-2">
          {wide ? (
            // The first column clears the shown row's indicator; the last keeps the cells' padding,
            // off the row's tinted edge.
            <Table className={cn(TABLE, "[&_tr>*:first-child]:pl-3 [&_tr>*:last-child]:pr-2")}>
              <TableHeader>
                <TableRow className="hover:bg-transparent">
                  {/* The payment takes the row's free width; the other columns, and the action at
                      the end, keep to their content beside it. */}
                  <TableHead scope="col" className="w-full">Payment</TableHead>
                  <TableHead scope="col">Status</TableHead>
                  <TableHead scope="col" className="text-right">
                    Credited
                  </TableHead>
                  <TableHead scope="col">
                    <span className="sr-only">Timeline</span>
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody className="tabular-nums">
                {payments.map(({ row, symbol, decimals, selection, isSelected }) => (
                  <TableRow
                    key={row.id}
                    data-testid="payment"
                    data-kind={row.kind}
                    aria-current={isSelected ? "true" : undefined}
                    className={SELECTED_ROW}
                  >
                    <TableCell>
                      <PaymentAmount row={row} symbol={symbol} decimals={decimals} />
                    </TableCell>
                    <TableCell>
                      <PaymentStatus row={row} />
                    </TableCell>
                    <TableCell className="text-right">
                      <CreditAndNet row={row} symbol={symbol} decimals={decimals} />
                    </TableCell>
                    <TableCell className="text-right">
                      <ViewButton selected={isSelected} id={row.id} onClick={() => onSelect(selection)} />
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          ) : (
            <ul className="flex flex-col divide-y border-y text-sm tabular-nums">
              {payments.map(({ row, symbol, decimals, selection, isSelected }) => (
                <li
                  key={row.id}
                  data-testid="payment"
                  data-kind={row.kind}
                  aria-current={isSelected ? "true" : undefined}
                  className={cn("flex flex-col gap-3 px-3 py-3", SELECTED_ROW)}
                >
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0">
                      <PaymentAmount row={row} symbol={symbol} decimals={decimals} />
                    </div>
                    <ViewButton selected={isSelected} id={row.id} onClick={() => onSelect(selection)} />
                  </div>
                  {/* The status and the credit (with what changed it, as the table's one money column),
                      each as wide as its value: where they do not fit one row, the credit goes under. */}
                  <dl className="flex flex-wrap gap-x-6 gap-y-3">
                    <div>
                      <dt className="text-muted-foreground">Status</dt>
                      <dd className="mt-1">
                        <PaymentStatus row={row} />
                      </dd>
                    </div>
                    <div>
                      <dt className="text-muted-foreground">Credited</dt>
                      <dd className="mt-1">
                        <CreditAndNet row={row} symbol={symbol} decimals={decimals} />
                      </dd>
                    </div>
                  </dl>
                </li>
              ))}
            </ul>
          )}
          {recentPayments.toggle}
        </section>
      )}
      {account.ledger.length > 0 && (
        <Subsection title="How this balance adds up" id="balance-lines-title">
          <p className="text-sm text-pretty text-muted-foreground">
            {unbroken("A bonus is this demo merchant's own promotion, not Phala Pay's.")}{" "}
            <LearnMore anchor="promotions-are-your-own-logic" topic="promotions in your ledger" />
          </p>
          {/* Each line: what moved the balance and by how much; under it, when and for which deposit. */}
          <ul className="flex flex-col divide-y border-y text-sm" aria-label="Balance lines">
            {recentLines.shown.map((line) => (
              <li key={`${line.deposit}-${line.kind}-${line.reason}-${line.at}`} data-testid="ledger-line" data-kind={line.kind}
                className="flex flex-col gap-1 py-3">
                <p className="flex items-baseline justify-between gap-4">
                  <span>
                    <span className="font-medium">{line.kind === "bonus" ? "Bonus" : "Credit"}</span>
                    <span className="text-muted-foreground"> · </span>
                    {/* Event names in mono; a bonus grant's label is prose. */}
                    <span className={cn(line.reason.startsWith("deposit.") && "font-mono text-mono")}>{line.reason}</span>
                  </span>
                  <span className="font-medium tabular-nums">{signedDollars(line.amount)}</span>
                </p>
                <p className="text-muted-foreground">
                  <span className="tabular-nums" title={time(line.at)}>{day(line.at)}</span> · <Hash value={line.deposit} />
                </p>
              </li>
            ))}
          </ul>
          {recentLines.toggle}
        </Subsection>
      )}
      {address !== null && (
        <div className="flex flex-col gap-2">
          <AddressView account={account} address={address} networks={networks} selected={selected} onSelect={onSelect} />
          <QueryState view={addressView} />
        </div>
      )}
    </div>
  );
}

/**
 * A payment on two lines that never wrap: its amount and the rate it was valued at, then its kind
 * and when it was created.
 */
function PaymentAmount({ row, symbol, decimals }: { row: PaymentRow; symbol: string; decimals: number | undefined }) {
  return (
    <>
      <div className="whitespace-nowrap">
        <span className="font-medium">{tokens(row.amount_atomic, symbol, decimals)}</span>
        {row.exchange_rate !== null && <span className="text-muted-foreground"> at {price(row.exchange_rate)} / {symbol}</span>}
      </div>
      <div className="whitespace-nowrap text-muted-foreground">
        {row.kind === "quote" ? "Quote" : "Deposit address"} · <span title={time(row.created)}>{day(row.created)}</span>
      </div>
    </>
  );
}

/** A payment's status, then whether it is final and swept, as text. */
function PaymentStatus({ row }: { row: PaymentRow }) {
  const meta = [row.final ? "final" : null, row.swept ? "swept" : null].filter((each) => each !== null);
  return (
    <div className="flex flex-col items-start gap-1">
      <StatusBadge tone={statusTone(row.status)}>{statusLabel(row.status)}</StatusBadge>
      {meta.length > 0 && <span className="text-muted-foreground">{meta.join(" · ")}</span>}
    </div>
  );
}

/**
 * A payment's money, in one column of the table and one item of the list: the credit, then under it what changed it (the bonus, a refund) and
 * the net where it differs, so no column is left holding only a dash.
 */
function CreditAndNet({ row, symbol, decimals }: { row: PaymentRow; symbol: string; decimals: number | undefined }) {
  const credit = row.tx_hash === null ? null : row.amount;
  return (
    <div className="whitespace-nowrap">
      <div className="font-medium">{credit === null ? "—" : dollars(credit)}</div>
      {row.bonus !== null && row.bonus !== 0 && <div className="text-muted-foreground">{signedDollars(row.bonus)} bonus</div>}
      {row.amount_refunded_atomic !== "0" && (
        <div className="text-muted-foreground">−{tokens(row.amount_refunded_atomic, symbol, decimals)} refunded</div>
      )}
      {credit !== null && row.net !== null && row.net !== credit && <div className="text-muted-foreground">Net {dollars(row.net)}</div>}
    </div>
  );
}

/** The deposit address as the product sees it: checked against its pins, and its payments. */
function AddressView({
  account,
  address,
  networks,
  selected,
  onSelect,
}: {
  account: Account;
  address: DepositAddressResponse;
  networks: Network[] | undefined;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
}) {
  const view = address.deposit_address;
  // Each of the address's networks as the product's selectors name it and its tokens.
  const named = (chainId: number) => networks?.find((each) => each.chain_id === chainId);
  const recent = useShowAll(view.payments, 3);
  return (
    <Subsection
      title="Deposit address"
      id="address-title"
      aside={
        address.verified ? (
          <StatusBadge tone="success" data-testid="deposit-address-verified">
            Verified
          </StatusBadge>
        ) : (
          <StatusBadge tone="danger">Not verified</StatusBadge>
        )
      }
    >
      <p className="text-sm text-pretty text-muted-foreground">
        {address.verified
          ? "The product's SDK recomputed it from its pins before showing it."
          : "The address does not match what the product's pins derive; it is not shown to the customer."}
      </p>
      <DataList className="divide-y border-y">
        {view.address !== null ? (
          <DataItem label="Address (every network)" data-testid="deposit-address">
            <ExplorerLink chainId={view.networks[0]?.chain_id} kind="address" value={view.address} copy />
          </DataItem>
        ) : (
          view.networks.map((network) => (
            <DataItem key={network.chain_id} label={`Address on ${named(network.chain_id)?.name ?? `chain ${network.chain_id}`}`}>
              <ExplorerLink chainId={network.chain_id} kind="address" value={network.address} copy />
            </DataItem>
          ))
        )}
        {view.networks.map((network) => {
          const known = named(network.chain_id);
          return (
            <DataItem key={network.chain_id} label={known?.name ?? `Chain ${network.chain_id}`} data-testid="deposit-address-network">
              {network.assets.map((asset) => tokenName(asset.asset.toUpperCase(), known?.testnet ?? true)).join(", ")}
            </DataItem>
          );
        })}
        <DataItem label="Metadata">
          <CodeBlock value={JSON.stringify(view.metadata, null, 2)} label="metadata" />
        </DataItem>
      </DataList>
      {view.payments.length === 0 ? (
        <Empty>No payments yet. Send a supported token to the address; per-transfer limits apply.</Empty>
      ) : (
        <ul className="flex flex-col divide-y border-y text-sm" aria-label="Payments the product sees" aria-live="polite">
          {recent.shown.map((payment) => {
            // The deposit's valuation, once the service recorded it.
            const rate = account.payments.find((row) => row.id === payment.deposit)?.exchange_rate ?? null;
            const token = assetOf(named(payment.chain_id), payment.asset);
            const symbol = (payment.asset ?? "token").toUpperCase();
            const isSelected = selected?.id === payment.deposit;
            return (
              <li
                key={payment.deposit}
                data-testid="address-payment"
                aria-current={isSelected ? "true" : undefined}
                className={cn("flex items-center gap-3 px-3 py-2", SELECTED_ROW)}
              >
                <span className="flex min-w-0 flex-1 flex-col items-start">
                  <span>
                    <span className="font-medium tabular-nums">{tokens(payment.amount_atomic, symbol, token?.decimals)}</span>{" "}
                    <span className="text-muted-foreground">
                      {payment.status === "seen"
                        ? `received, ${payment.confirmations ?? 0} confirmation${payment.confirmations === 1 ? "" : "s"}`
                        : rate === null
                          ? "recorded as a deposit"
                          : `credited at ${price(rate)} / ${symbol}`}
                    </span>
                  </span>
                  <ExplorerLink chainId={payment.chain_id} kind="tx" value={payment.tx_hash} />
                </span>
                <ViewButton
                  selected={isSelected}
                  id={payment.deposit}
                  onClick={() => onSelect({ kind: "deposit", id: payment.deposit })}
                />
              </li>
            );
          })}
        </ul>
      )}
      {recent.toggle}
    </Subsection>
  );
}
