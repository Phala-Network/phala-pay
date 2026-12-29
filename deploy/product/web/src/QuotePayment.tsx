import { assetSymbol, samePaymentOption, type CheckoutStatus, type PaymentOption } from "@phala/pay";
import type { Appearance, PaymentElementStep } from "@phala/pay-react";
import { useQueryClient } from "@tanstack/react-query";
import { CircleCheck, Info, QrCode } from "lucide-react";
import { Suspense, lazy, useId, useState } from "react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldError, FieldLabel } from "@/components/ui/field";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";
import type { Account, CreatedQuote, Network } from "./api.js";
import { assetOf, networkOf } from "./chains.js";
import { ExplorerLink, TOUCH, loadSdk } from "./common.js";
import type { QueryView } from "./queryView.js";
import { dollars, percent, presetDollars, signedDollars } from "./format.js";
import { FundWallet } from "./Funding.js";
import { keys, useCreateQuote } from "./queries.js";
import type { PaidWith } from "./testTokens.js";
import { OptionsSkeleton, OptionsState, TokenTerms, type SiteOption } from "./PaymentOptions.js";

// The payment form's fields put each label above its control, so every control in the card (the
// method tabs, the amounts, the network, the tokens, the pay button) starts on one left edge.

const PaymentElement = lazy(() => loadSdk().then((sdk) => ({ default: sdk.PaymentElement })));

// While a quote can still be paid at its locked price; the SDK's status line says what happened
// after (expired, …) and holds the one countdown.
const PAYABLE: ReadonlySet<CheckoutStatus> = new Set(["loading", "waiting", "seen", "confirming"]);

/**
 * An exact-amount payment: the amount, then the SDK's `<PaymentElement>`, which offers the tokens,
 * has the quote created when the customer pays (this page's own button submits it), and then shows
 * its checkout; once credited, one confirmation of what the balance gained.
 */
export function QuotePayment({
  account,
  networks,
  options,
  option,
  onOptionChange,
  session,
  appearance,
  onQuote,
  onCredited,
  onNewTopUp,
}: {
  account: Account | null;
  networks: QueryView<Network[]>;
  options: SiteOption[];
  option: SiteOption | undefined;
  onOptionChange: (option: PaymentOption) => void;
  session: CreatedQuote | null;
  appearance: Appearance;
  onQuote: (created: CreatedQuote) => void;
  onCredited: () => void;
  onNewTopUp: () => void;
}) {
  const [preset, setPreset] = useState<number | "custom">(2000);
  const [custom, setCustom] = useState("");
  const [invalid, setInvalid] = useState<string | null>(null);
  // The element's step, `null` until its code has loaded and it can be submitted.
  const [step, setStep] = useState<PaymentElementStep | null>(null);
  // Each top-up's element: a new one starts from the options.
  const [round, setRound] = useState(0);
  const [status, setStatus] = useState<CheckoutStatus | null>(null);
  // The wallet that held too little for the quote, so the checkout sent nothing.
  const [short, setShort] = useState<PaidWith | null>(null);
  const quote = useCreateQuote();
  const queryClient = useQueryClient();
  const id = useId();
  const asset = option?.token;
  const min = Math.max(account?.min_amount ?? 100, asset?.min_amount ?? 0);
  const max = account?.max_amount ?? 100_000;
  const decimal = /^(\d+)(?:\.(\d{1,2}))?$/.exec(custom.trim());
  const customCents = decimal === null ? NaN : Number(decimal[1]) * 100 + Number((decimal[2] ?? "").padEnd(2, "0"));
  const cents = preset === "custom" ? customCents : preset;
  const valid = Number.isSafeInteger(cents) && cents >= min && cents <= max;
  const ready = account !== null && networks.data !== undefined;
  const choosing = step === null || step === "options" || step === "creating";

  const createQuote = async (chosen: PaymentOption, { idempotencyKey }: { idempotencyKey: string }) => {
    if (!valid) throw new Error("Invalid payment amount");
    const created = await quote.mutateAsync({ idempotencyKey, amount: cents, chainId: chosen.chain_id, asset: chosen.asset });
    onQuote(created);
    return { clientSecret: created.client_secret, expectedAddress: created.expected_address, apiBase: account?.api_base ?? "" };
  };
  const amounts = [
    ...(account?.presets ?? [500, 2000, 5000]).map((each) => ({ value: String(each), label: presetDollars(each) })),
    { value: "custom", label: "Custom" },
  ];
  const minutes = Math.round((asset?.quote_ttl_seconds ?? 900) / 60);
  const paying = session === null ? undefined : options.find((each) => samePaymentOption(each, session));
  const bps = paying?.token.bonus_bps ?? 0;
  // As the payment element's own submit would read.
  const symbol = option === undefined ? null : assetSymbol(option.asset);
  const submitText = symbol === null ? "Pay" : valid ? `Pay ${dollars(cents)} in ${symbol}` : `Pay in ${symbol}`;

  return (
    // The form's fields apart; the checkout close to the bonus over it, as the receipt under it.
    // On a phone, from the payer's click until the payment is credited, the checkout's place, so that
    // nothing under it moves as the quote and its details arrive (src/index.css).
    <div className={cn("flex flex-1 flex-col", choosing ? "gap-5" : "gap-3",
      step !== null && step !== "options" && status !== "credited" && "max-sm:min-h-demo-checkout")}>
      {choosing && (
        <>
          <Field>
            <FieldLabel id={`${id}-amount-label`} asChild>
              <span>Amount</span>
            </FieldLabel>
            <SegmentedControl
              value={String(preset)}
              onValueChange={(value) => {
                setInvalid(null);
                setPreset(value === "custom" ? "custom" : Number(value));
              }}
              aria-labelledby={`${id}-amount-label`}
              aria-describedby={preset !== "custom" && invalid !== null ? `${id}-error` : undefined}
              disabled={!ready || step === "creating"}
            >
              {amounts.map((each) => (
                <SegmentedControlItem key={each.value} value={each.value} className="tabular-nums">
                  {each.label}
                </SegmentedControlItem>
              ))}
            </SegmentedControl>
            {/* A preset out of the token's range has no field of its own: its error under the amounts. */}
            {preset !== "custom" && invalid !== null && <FieldError id={`${id}-error`}>{invalid}</FieldError>}
          </Field>
          {preset === "custom" && (
            <Field>
              <FieldLabel htmlFor={`${id}-amount`}>
                Custom<span className="sr-only"> amount (USD)</span>
              </FieldLabel>
              <InputGroup className={TOUCH}>
                <InputGroupAddon>
                  <InputGroupText>$</InputGroupText>
                </InputGroupAddon>
                <InputGroupInput
                  id={`${id}-amount`}
                  inputMode="decimal"
                  placeholder="25.00"
                  className="h-full tabular-nums"
                  aria-invalid={invalid !== null}
                  aria-describedby={invalid === null ? undefined : `${id}-error`}
                  value={custom}
                  onChange={(event) => {
                    setInvalid(null);
                    setCustom(event.target.value);
                  }}
                />
              </InputGroup>
              {invalid !== null && <FieldError id={`${id}-error`}>{invalid}</FieldError>}
            </Field>
          )}
        </>
      )}
      {/* While the quote is payable: the demo merchant's bonus on its token. */}
      {step === "checkout" && session !== null && bps > 0 && PAYABLE.has(status ?? "loading") && (
        <p className="flex min-w-0 items-start gap-2 text-sm text-pretty text-muted-foreground">
          <Info className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <span>
            <span className="text-success">+{percent(bps)} {session.asset.toUpperCase()} bonus</span>, the demo merchant's promotion
          </span>
        </p>
      )}
      {/* Once credited, the confirmation takes the checkout's place, as its next action does. */}
      <div hidden={status === "credited"}>
        <OptionsState networks={networks} options={options} appearance={appearance}>
          <Suspense fallback={<OptionsSkeleton appearance={appearance} />}>
            <PaymentElement
              key={round}
              id={`${id}-payment`}
              hideSubmit
              options={options}
              value={option}
              onOptionChange={onOptionChange}
              amount={valid ? cents : undefined}
              createQuote={createQuote}
              disabled={!ready}
              renderDetail={(each) => <TokenTerms asset={assetOf(networkOf(networks.data, each.chain_id), each.asset)} />}
              appearance={appearance}
              onChange={(state) => {
                setStep(state.step);
                setStatus(state.checkout?.status ?? null);
                if (state.step === "options") {
                  setShort(null);
                  onNewTopUp();
                  // Back from a quote, a new top-up starts from the default amount.
                  if (step === "checkout") {
                    setPreset(2000);
                    setCustom("");
                    setInvalid(null);
                  }
                }
                if (state.checkout !== null) {
                  void queryClient.invalidateQueries({ queryKey: keys.timelines });
                }
              }}
              onWalletError={(error, wallet) => setShort(error.code === "insufficient_balance" ? wallet : null)}
              onSuccess={onCredited}
            />
          </Suspense>
        </OptionsState>
      </div>
      {choosing && (
        <div className="flex flex-col gap-2">
          <Button
            type="submit"
            form={`${id}-payment`}
            size="lg"
            className="w-full"
            disabled={step === null || step === "creating" || !ready || option === undefined}
            onClick={(event) => {
              // An amount out of range stops the submit here, before a quote is asked for.
              setInvalid(valid ? null : `Enter an amount between ${dollars(min)} and ${dollars(max)} with up to two decimal places.`);
              if (!valid) event.preventDefault();
            }}
          >
            {step === "creating" ? "Starting your payment…" : submitText}
          </Button>
          <p className="text-sm text-pretty text-muted-foreground">
            Price locked for {minutes} minutes; other amounts at the market rate.
          </p>
        </div>
      )}
      {/* Until the checkout opens, its place: the card keeps the height of its tallest state (from
          sm, src/index.css), and this takes the spare height of the form's, so the form does not
          sit over an empty card. It is no taller than its content, which the spare height always exceeds, so its going moves nothing. */}
      {choosing && (
        <div data-testid="checkout-placeholder"
          className="hidden flex-1 flex-col items-center justify-center gap-3 rounded-lg border border-dashed px-6 py-4 text-center text-sm text-pretty text-muted-foreground sm:flex">
          <QrCode aria-hidden="true" strokeWidth={1.5} className="size-8" />
          <p className="max-w-64">Your checkout opens here: pay from a browser wallet, by QR code, or by manual transfer.</p>
        </div>
      )}
      {short !== null && status === "waiting" && session !== null && paying !== undefined && (
        <FundWallet network={paying.network} token={paying.token} needed={BigInt(session.amount_atomic)} wallet={short} />
      )}
      {status === "credited" && session !== null && account !== null && <Credited session={session} account={account} bps={bps} />}
      {status === "credited" && (
        <Button type="button" variant="secondary" size="lg" className="w-full" onClick={() => setRound((each) => each + 1)}>
          Start a new top-up
        </Button>
      )}
    </div>
  );
}

/**
 * The credited payment: the credit, the demo merchant's bonus on it, and the new total, side by
 * side, with the paying transaction. The amounts come from the product's own ledger as it applies
 * the webhook; until its row arrives, each keeps its place, so the confirmation does not grow.
 */
function Credited({ session, account, bps }: { session: CreatedQuote; account: Account; bps: number }) {
  const row = account.payments.find((each) => each.quote === session.quote && each.id.startsWith("dep_"));
  // The bonus once the ledger has credited it: `null` on a row polled before then, as no row.
  const bonus = row?.bonus ?? undefined;
  const symbol = session.asset.toUpperCase();
  const pending = <Skeleton className="h-[1lh] w-12" />;
  return (
    <Alert variant="success" data-testid="payment-credited">
      <CircleCheck aria-hidden="true" />
      <AlertTitle>Payment credited</AlertTitle>
      <AlertDescription>
        {/* On a phone, a receipt: each label beside its value, the values in a column at least as
            wide as a pending value's place. From sm, the labels on one row and the values on the
            next, so the values stay level when a label wraps; the bonus's column as wide as its
            label, the others sharing the rest. Either way a value arriving moves nothing. */}
        <dl className="mt-2 grid grid-cols-[minmax(0,1fr)_minmax(3rem,auto)] gap-x-2 gap-y-1 tabular-nums [&>div]:contents sm:grid-flow-col sm:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] sm:grid-rows-[auto_auto] sm:gap-x-4 sm:[&>div]:row-span-2 sm:[&>div]:grid sm:[&>div]:grid-rows-subgrid sm:[&_dt]:self-end">
          <div>
            <dt className="text-muted-foreground">Credit</dt>
            <dd className="text-right font-medium sm:text-left">{dollars(session.amount)}</dd>
          </div>
          {/* The bonus and the total where the token earns one: the token's terms say so at once. */}
          {bps > 0 && (
            <div data-testid={bonus === undefined ? undefined : "bonus-credited"}>
              <dt className="text-muted-foreground">
                {symbol} bonus +{percent(bps)}
              </dt>
              <dd className="text-right font-medium sm:text-left">{bonus === undefined ? pending : signedDollars(bonus)}</dd>
            </div>
          )}
          {bps > 0 && (
            <div>
              <dt className="text-muted-foreground">Total</dt>
              <dd className="text-right font-medium sm:text-left">{bonus === undefined ? pending : dollars(session.amount + bonus)}</dd>
            </div>
          )}
        </dl>
        {/* Until the transaction's hash arrives, its place: an unseen hash, as long and as wrapped. */}
        <p className="mt-3 flex flex-wrap items-center gap-x-3">
          <span className="text-muted-foreground">Transaction</span>
          {row?.tx_hash == null
            ? <span aria-hidden="true" className="invisible"><ExplorerLink chainId={session.chain_id} kind="tx" value={`0x${"0".repeat(64)}`} copy /></span>
            : <ExplorerLink chainId={session.chain_id} kind="tx" value={row.tx_hash} copy />}
        </p>
      </AlertDescription>
    </Alert>
  );
}
