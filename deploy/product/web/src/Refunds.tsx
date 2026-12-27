import { useMutation } from "@tanstack/react-query";
import { ChevronDown, CircleAlert, CircleCheck } from "lucide-react";
import { useId, useRef, useState, type SubmitEvent } from "react";
import { isAddress, isHash, parseUnits } from "viem";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { CodeBlock } from "@/components/ui/code-block";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Field, FieldLabel } from "@/components/ui/field";
import { Hash } from "@/components/ui/hash";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { StatusBadge } from "@/components/ui/status-badge";
import { cn } from "@/lib/utils";
import { TIMELINE_REFUNDS, isTerminalApiError, refundsTotal, type Deposit, type Refund, type Timeline } from "./api.js";
import { assetOf, networkOf } from "./chains.js";
import {
  DataItem,
  DataList,
  ExplorerLink,
  Subsection,
  LearnMore,
  TOUCH,
  describe,
  errorMessage,
  statusTone,
  useShowAll,
  wallet,
} from "./common.js";
import { statusLabel, tokens } from "./format.js";
import { useCancelRefund, useCreateRefund, useMarkRefundPaid, useNetworks } from "./queries.js";
import { unbroken } from "./text.js";

/**
 * The refund flow (design D5): declare the refund, pay it from the treasury the deposit's address
 * pays, attach the transaction; the service verifies it at finality. On staging the product holds
 * no keys and the treasury is Phala's finance Safe, so the visitor plays the merchant's finance
 * team: a payment from the treasury succeeds, and one from any other wallet fails verification.
 */
export function Refunds({ timeline, deposit }: { timeline: Timeline; deposit: Deposit }) {
  const networks = useNetworks().data;
  const token: RefundToken = {
    chainId: deposit.chain_id,
    symbol: (deposit.asset ?? "token").toUpperCase(),
    decimals: assetOf(networkOf(networks, deposit.chain_id), deposit.asset)?.decimals,
  };
  // The most recent refunds (newest first); the rest on request.
  const recent = useShowAll(timeline.refunds, 3);
  const refundable = deposit.final && (deposit.status === "credited" || deposit.status === "rejected");
  return (
    <Subsection title="Refunds" id="refunds-title">
      <p className="text-sm text-pretty text-muted-foreground">
        {unbroken("Pay refunds from the treasury; Phala Pay verifies them once final.")}{" "}
        <LearnMore anchor="3-refunds" topic="refunds" />
      </p>
      {refundable && networks === undefined ? (
        <p className="text-sm text-muted-foreground">Refunds open once the networks have loaded.</p>
      ) : refundable ? (
        <RefundForm deposit={deposit} refunds={timeline.refunds} token={token} />
      ) : (
        <p data-testid="refund-unavailable" className="text-sm text-muted-foreground">
          {deposit.status === "reversed"
            ? "A reversed deposit cannot be refunded."
            : "Refunds need a final deposit (the service answers 400 deposit_not_final before)."}
        </p>
      )}
      {timeline.refunds.length > 0 && (
        <ul className="flex flex-col divide-y border-y" aria-label="Refunds of this deposit">
          {recent.shown.map((refund) => (
            <RefundItem key={refund.id} refund={refund} token={token} />
          ))}
        </ul>
      )}
      {recent.toggle}
    </Subsection>
  );
}

/** The refunded deposit's token; its decimals are unknown for one the service no longer supports. */
interface RefundToken {
  chainId: number;
  symbol: string;
  decimals: number | undefined;
}

/** One row: the amount, the destination, and the button. */
function RefundForm({ deposit, refunds, token }: { deposit: Deposit; refunds: Refund[]; token: RefundToken }) {
  const { symbol, decimals } = token;
  const unit = decimals === undefined ? "atomic units" : symbol;
  // As the service counts it: less the succeeded refunds and those still pending, which reserve
  // their amount. Unknown (`null`) once older refunds may be missing from the timeline.
  const remaining =
    refunds.length < TIMELINE_REFUNDS
      ? BigInt(deposit.amount_atomic) - refundsTotal(refunds, "pending", "succeeded")
      : null;
  const [amount, setAmount] = useState("");
  const [destination, setDestination] = useState(deposit.from_address);
  const [invalid, setInvalid] = useState<string | null>(null);
  const create = useCreateRefund();
  // The refund being declared and its idempotency key: kept while its outcome is unknown, so that a
  // retry is the same request and reserves nothing twice; dropped once the service has answered.
  const attempt = useRef<{ request: string; key: string } | null>(null);
  const amountId = useId();
  const destinationId = useId();
  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    let atomic: bigint;
    try {
      atomic = parseUnits(amount.trim(), decimals ?? 0);
    } catch {
      setInvalid(`Enter an amount of ${unit}.`);
      return;
    }
    if (atomic <= 0n || (remaining !== null && atomic > remaining)) {
      setInvalid(remaining === null ? `Enter an amount of ${unit}.` : `Enter at most ${tokens(remaining.toString(), symbol, decimals)}.`);
      return;
    }
    const address = destination.trim();
    if (!isAddress(address)) {
      setInvalid("Enter a 0x address for the destination.");
      return;
    }
    setInvalid(null);
    const refund = { deposit: deposit.id, amountAtomic: atomic.toString(), destinationAddress: address };
    const request = JSON.stringify(refund);
    if (attempt.current?.request !== request) {
      attempt.current = { request, key: crypto.randomUUID() };
    }
    create.mutate(
      { ...refund, idempotencyKey: attempt.current.key },
      {
        onSuccess: () => {
          attempt.current = null;
          setAmount("");
        },
        onError: (error) => {
          if (isTerminalApiError(error)) attempt.current = null;
        },
      },
    );
  };
  const error = invalid ?? (create.error === null ? null : `Could not declare the refund: ${describe(create.error)}.`);
  return (
    <form className="flex flex-col gap-3" onSubmit={submit} aria-label="Declare a refund">
      {/* Labels on one line, controls on the next: each field spans both rows of the form's grid. */}
      <div className="grid gap-3 sm:grid-cols-[7rem_minmax(0,1fr)_auto] sm:grid-rows-[auto_auto] sm:gap-y-2">
        <Field className="sm:row-span-2 sm:grid sm:grid-rows-subgrid">
          <FieldLabel htmlFor={amountId}>Amount ({unit})</FieldLabel>
          <Input
            id={amountId}
            inputMode="decimal"
            className={cn("tabular-nums", TOUCH)}
            aria-describedby={`${amountId}-limit`}
            value={amount}
            onChange={(event) => setAmount(event.target.value)}
          />
        </Field>
        <Field className="sm:row-span-2 sm:grid sm:grid-rows-subgrid">
          <FieldLabel htmlFor={destinationId}>Destination</FieldLabel>
          {/* Two lines, so the whole address is in view at any width. */}
          <Textarea
            id={destinationId}
            rows={2}
            className="resize-none font-mono text-mono break-all"
            spellCheck={false}
            value={destination}
            onChange={(event) => setDestination(event.target.value)}
          />
        </Field>
        <Button type="submit" variant="secondary" className={cn(TOUCH, "sm:col-start-3 sm:row-start-2 sm:self-start")} disabled={create.isPending}>
          {create.isPending ? "Declaring…" : "Declare refund"}
        </Button>
      </div>
      <p id={`${amountId}-limit`} className="text-sm text-muted-foreground">
        {remaining === null ? "To" : `At most ${tokens(remaining.toString(), symbol, decimals)}, to`} the payer's address unless you change it.
      </p>
      {error !== null && <ErrorAlert text={error} />}
    </form>
  );
}

/**
 * A refund: one line (its id, amount, and status) that opens to the transfer to pay, the form that
 * attaches it, and the outcome, in the page's flow.
 */
function RefundItem({ refund, token }: { refund: Refund; token: RefundToken }) {
  const { chainId, symbol, decimals } = token;
  // Closed until opened: a refund's row is one line, its transfer and forms in the page's flow below
  // it once opened.
  const [open, setOpen] = useState(false);
  const [hash, setHash] = useState("");
  const [logIndex, setLogIndex] = useState("");
  const [invalid, setInvalid] = useState<string | null>(null);
  const mark = useMarkRefundPaid();
  const cancel = useCancelRefund();
  // "Pay it from my wallet instead": the visitor's own wallet pays the transfer, whose hash is
  // then attached like the treasury's would be.
  const pay = useMutation({
    mutationFn: async (transfer: NonNullable<Refund["transfer"]>) => {
      const { transferTokens } = await wallet();
      return transferTokens(chainId, { contract: transfer.token, symbol, decimals }, transfer.to, BigInt(transfer.amount_atomic));
    },
    onSuccess: setHash,
  });
  const hashId = useId();
  const indexId = useId();
  const markPaid = (event: SubmitEvent) => {
    event.preventDefault();
    const trimmed = hash.trim();
    if (!isHash(trimmed)) {
      setInvalid("Enter the 0x transaction hash of the payment.");
      return;
    }
    const index = logIndex.trim() === "" ? null : Number(logIndex);
    if (index !== null && !(Number.isSafeInteger(index) && index >= 0)) {
      setInvalid("The receipt log index is a whole number.");
      return;
    }
    setInvalid(null);
    mark.mutate({ refund: refund.id, transactionHash: trimmed, receiptLogIndex: index });
  };
  const pending = mark.isPending || cancel.isPending || pay.isPending;
  const failed = mark.error ?? cancel.error;
  const error = invalid ?? (failed === null ? null : describe(failed));
  const transfer = refund.transfer;
  return (
    <li data-testid="refund" data-refund={refund.id} data-status={refund.status}>
      <Collapsible open={open} onOpenChange={setOpen}>
        <CollapsibleTrigger
          className="group/trigger grid min-h-11 w-full grid-cols-[minmax(0,1fr)_auto_auto] items-center gap-x-3 py-2 text-left text-sm transition-colors hover:bg-muted/60"
        >
          <span className="flex min-w-0 flex-wrap items-baseline gap-x-3">
            <span className="sr-only">Refund </span>
            <span className="font-medium tabular-nums">{tokens(refund.amount_atomic, symbol, decimals)}</span>
            <Hash value={refund.id} />
          </span>
          <StatusBadge tone={statusTone(refund.status)}>{statusLabel(refund.status)}</StatusBadge>
          <ChevronDown
            className="size-4 text-muted-foreground transition-transform group-data-[state=open]/trigger:rotate-180 motion-reduce:transition-none"
            aria-hidden="true"
          />
        </CollapsibleTrigger>
        <CollapsibleContent className="flex flex-col gap-4 pb-4">
          <DataList>
            <DataItem label="To">
              <ExplorerLink chainId={chainId} kind="address" value={refund.destination_address} />
            </DataItem>
          </DataList>
          {transfer !== null && (
            <>
              <div className="flex flex-col gap-2" data-testid="refund-transfer">
                <p className="text-sm font-medium">Pay exactly this transfer from the treasury, then attach its hash:</p>
                <DataList className="border-l pl-3">
                  <DataItem label="From (treasury)">
                    <Hash value={transfer.from} copyLabel="Copy treasury address" />
                  </DataItem>
                  <DataItem label="Token contract">
                    <Hash value={transfer.token} copyLabel="Copy token contract" />
                  </DataItem>
                  <DataItem label="To">
                    <Hash value={transfer.to} copyLabel="Copy destination address" />
                  </DataItem>
                  <DataItem label="Amount" className="tabular-nums">
                    {tokens(transfer.amount_atomic, symbol, decimals)}{" "}
                    <span className="font-mono text-mono text-muted-foreground">({transfer.amount_atomic})</span>
                  </DataItem>
                </DataList>
                <p className="text-sm text-muted-foreground">Calldata</p>
                <CodeBlock value={transfer.data} label="calldata" className="break-all whitespace-pre-wrap" />
              </div>
              <form className="flex flex-col gap-3" onSubmit={markPaid} aria-label={`Mark refund ${refund.id} paid`}>
                <Field>
                  <FieldLabel htmlFor={hashId}>Transaction hash of the payment</FieldLabel>
                  <Input
                    id={hashId}
                    className={cn("font-mono md:text-mono", TOUCH)}
                    spellCheck={false}
                    placeholder="0x…"
                    value={hash}
                    onChange={(event) => setHash(event.target.value)}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor={indexId}>Receipt log index (optional)</FieldLabel>
                  <Input
                    id={indexId}
                    inputMode="numeric"
                    className={cn("tabular-nums", TOUCH)}
                    aria-describedby={`${indexId}-hint`}
                    value={logIndex}
                    onChange={(event) => setLogIndex(event.target.value)}
                  />
                  <p id={`${indexId}-hint`} className="text-sm text-muted-foreground">
                    When one transaction pays several refunds.
                  </p>
                </Field>
                <div className="flex flex-wrap gap-2">
                  <Button type="submit" variant="secondary" className={TOUCH} disabled={pending}>
                    {mark.isPending ? "Submitting…" : "Mark paid"}
                  </Button>
                  <Button type="button" variant="ghost" className={TOUCH} disabled={pending} onClick={() => cancel.mutate(refund.id)}>
                    {cancel.isPending ? "Canceling…" : "Cancel refund"}
                  </Button>
                </div>
              </form>
              <div className="flex flex-col items-start gap-1 border-t pt-4">
                <p className="text-sm text-pretty text-muted-foreground">
                  Not the treasury (on this demo, Phala's Safe)? Pay the same transfer from your own wallet and mark it
                  paid to see verification fail with <code className="font-mono text-mono">sender_mismatch</code>.
                </p>
                <Button type="button" variant="secondary" className={TOUCH} disabled={pending} onClick={() => pay.mutate(transfer)}>
                  {pay.isPending ? "Confirm in your wallet…" : "Pay it from my wallet instead"}
                </Button>
              </div>
            </>
          )}
          {refund.status === "pending" && refund.transaction_hash !== null && (
            <p role="status" className="text-sm">
              Marked paid with <ExplorerLink chainId={chainId} kind="tx" value={refund.transaction_hash} />. Verifying once
              the transaction is final; the amount stays reserved meanwhile.
            </p>
          )}
          {refund.status === "succeeded" && (
            <Alert variant="success">
              <CircleCheck aria-hidden="true" />
              <AlertTitle>Refund verified</AlertTitle>
              <AlertDescription>
                The service verified the treasury's transfer at finality and sent{" "}
                <code className="font-mono text-mono">deposit.refunded</code>, which took the refunded share back
                from the balance.
              </AlertDescription>
            </Alert>
          )}
          {refund.status === "failed" && (
            <Alert variant="destructive" role="status">
              <CircleAlert aria-hidden="true" />
              <AlertTitle>Refund failed verification</AlertTitle>
              <AlertDescription>
                <code className="font-mono text-mono">{refund.failure_reason}</code>: {refund.failure_explanation} Its
                reservation of the deposit is released; declare a new refund and pay it from the treasury.
              </AlertDescription>
            </Alert>
          )}
          {refund.status === "canceled" && (
            <p className="text-sm text-muted-foreground">No payment was attached before it was canceled.</p>
          )}
          {error !== null && <ErrorAlert text={error} />}
          {pay.isError && <ErrorAlert text={errorMessage(pay.error, "The wallet did not send it.")} />}
        </CollapsibleContent>
      </Collapsible>
    </li>
  );
}

function ErrorAlert({ text }: { text: string }) {
  return (
    <Alert variant="destructive">
      <CircleAlert aria-hidden="true" />
      <AlertDescription>{text}</AlertDescription>
    </Alert>
  );
}
