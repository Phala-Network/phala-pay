"use client";

import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { isHash, type Hash, type WalletClient } from "viem";
import type { CheckoutErrorCode, CheckoutState, CheckoutStatus } from "@phala/pay";
import { networkName, transactionUrl } from "@phala/pay";
import {
  formatAmount,
  formatCountdown,
  formatMinorAmount,
  formatTokenAmount,
  formatWait,
  tokenAmount,
} from "@phala/pay";
import { quoteTransfer } from "@phala/pay";
import type { ClientQuote } from "@phala/pay";
import { WalletError, checkQuote, payWithWallet, submitTransaction, trackPayment, type EthereumProvider } from "@phala/pay";
import { rootProps, type Appearance } from "./appearance.js";
import { AssetIcon, NetworkIcon } from "./Icons.js";
import { CopyButton, Field } from "./Field.js";
import { ExternalGlyph, ToneGlyph } from "./Glyphs.js";
import { QrCode } from "./QrCode.js";
import { useCheckout } from "./useCheckout.js";
import { useIsomorphicLayoutEffect } from "./useIsomorphicLayoutEffect.js";
import { isTouchDevice, useWallets, type WalletChoice } from "./wallets.js";

export interface CheckoutProps {
  /** The quote's `client_secret`, from your backend's `POST /v1/quotes`. */
  clientSecret: string;
  /**
   * The quote's `address` as your backend's SDK recomputed it from the pinned forwarder
   * (`PhalaPay(forwarder=…)` in Python). Required: when the service's quote names another
   * address, the checkout fails closed and shows nothing to pay.
   */
  expectedAddress: string;
  /** The service origin, for example `https://topup.example.com`. */
  apiBase: string;
  /** Called once when the payment is credited, with the quote: its `amount_credited` is what was
   * credited, which differs from `amount` for a payment of another amount, for example. Fulfil
   * from the `deposit.credited` webhook, not here. */
  onSuccess?: ((quote: ClientQuote) => void) | undefined;
  /** Called once when the quote expires or is canceled without a payment. When the payer sent a
   * payment, said "I've paid", or has a request open in their wallet, any of which may still pay, it
   * is called only when they press "Start a new payment", which the checkout then offers with a
   * warning ten minutes later; or as soon as the wallet rejects that request. */
  onExpire?: ((quote: ClientQuote) => void) | undefined;
  /** Called whenever the checkout's status, `txHash`, or `inFlight` changes, like Stripe Elements'
   * `onChange`: for example, to hide your own "new payment" control while `inFlight`, and to keep
   * `txHash` with the client secret for a reload. */
  onChange?: (state: CheckoutChange) => void;
  /** Called once each time the wallet returns the transaction it sent, with its hash and the quote it
   * pays: store them to resume with `txHash`. It is called even when the wallet approves after the
   * checkout unmounted, as long as the page itself is still open. A sped-up transaction's new hash
   * comes from `onChange`. */
  onSent?: ((txHash: Hash, quote: ClientQuote) => void) | undefined;
  /** A payment already sent for this quote, the `txHash` that `onChange` reported, to resume after
   * a reload: the checkout follows it instead of offering to pay again. */
  txHash?: string | undefined;
  /** Called when the wallet tab could not send the payment, with the `WalletError` and the wallet
   * it tried (the chosen browser wallet's provider, or `walletClient`): for example on
   * `insufficient_balance` (nothing was sent), to offer your own way to fund that wallet. The
   * checkout shows the error's message itself. */
  onWalletError?: ((error: WalletError, wallet: WalletClient | EthereumProvider) => void) | undefined;
  appearance?: Appearance;
  /** Milliseconds between status reads; default 3000. */
  pollInterval?: number | undefined;
  className?: string;
  /** The wallet button's label, followed by the wallet's name; default "Pay with <wallet name>", or
   * "Pay with your wallet" for `walletClient`. */
  buttonText?: string;
  /** Your page's connected wallet, for example wagmi's `useWalletClient().data`. When set, the
   * wallet tab pays with it and its account instead of listing the browser's wallets. */
  walletClient?: WalletClient | undefined;
}

/** What `<Checkout onChange>` receives: the quote's state, and the payment the payer sent. */
export interface CheckoutChange extends CheckoutState {
  /** The transaction the wallet sent for this quote, or `txHash` on resume; `null` before then, and
   * again once it is known to have paid nothing (it failed, or was replaced or canceled). */
  txHash: string | null;
  /** Whether a payment may be on its way: do not let the payer pay again. True from when one is sent,
   * reported with "I've paid", or seen, until it is final. When the quote closes (`status` is then
   * `expired` or `canceled`) on one not seen, or on a request the wallet has not answered, it is true
   * for ten more minutes, or until the wallet rejects that request. */
  inFlight?: boolean;
  /** Whether the payer pressed "I've paid" on this checkout; it is not remembered across a reload. */
  claimed?: boolean;
}

type Method = "wallet" | "qr" | "manual";

const METHODS: { id: Method; label: string }[] = [
  { id: "wallet", label: "Wallet" },
  { id: "qr", label: "QR code" },
  { id: "manual", label: "Manual" },
];

/** A checkout for one quote: pay from a browser wallet, by QR code, or manually, with live status. */
export function Checkout({ appearance, className, ...props }: CheckoutProps) {
  return (
    <div {...rootProps(appearance, className)}>
      <CheckoutContent {...props} />
    </div>
  );
}

type ContentProps = Omit<CheckoutProps, "appearance" | "className"> & {
  /** Whether the component around it offers the new payment itself. */
  embedded?: boolean;
};

/** The checkout without its `.pp-root`, for a component that is itself inside one. */
export function CheckoutContent(props: ContentProps) {
  const notified = useRef(new Set<string>());
  // Per quote: a new one starts with no payment sent and no checks.
  return <QuoteCheckout key={props.clientSecret} notified={notified} {...props} />;
}

/**
 * How long after the quote closed a payment not seen (see `Unseen`) is waited for before a new one is
 * offered: two of the service's five-minute discovery passes.
 */
const SETTLE_MS = 10 * 60_000;

/** What may still pay a closed quote: a transaction sent, a request open in the wallet, or a payment
 * the payer reported. */
type Unseen = "sent" | "requested" | "claimed";

function QuoteCheckout({
  clientSecret,
  expectedAddress,
  apiBase,
  onSuccess,
  onExpire,
  onChange,
  onWalletError,
  pollInterval,
  buttonText,
  walletClient,
  txHash: resumed,
  onSent,
  embedded = false,
  notified,
}: ContentProps & { notified: { current: Set<string> } }) {
  const { status, quote, error, reconnecting, refresh } = useCheckout({
    clientSecret,
    expectedAddress,
    apiBase,
    ...(pollInterval === undefined ? {} : { pollInterval }),
  });
  // The payment sent from the wallet here.
  const [sent, setSent] = useState<{ hash: Hash; wallet: WalletClient | EthereumProvider } | null>(null);
  // A transaction that paid nothing.
  const [failed, setFailed] = useState<{ hash: Hash; reason: "reverted" | "replaced" } | null>(null);
  // Kept across payment methods and the quote's expiry: a request the wallet has not answered still
  // pays when approved, so no other is made until it answers.
  const [walletStep, setWalletStep] = useState<WalletStep>({ kind: "idle" });
  const check = usePaymentCheck(clientSecret, apiBase);
  const lastHash = sent?.hash ?? (resumed !== undefined && isHash(resumed) ? resumed : null);
  const failure = failed !== null && failed.hash === lastHash ? failed : null;
  const txHash = failure === null ? lastHash : null;

  // The quote closed on a payment that may still arrive.
  const closed = status === "expired" || status === "canceled";
  const unseen: Unseen | null = !closed
    ? null
    : txHash !== null
      ? "sent"
      : walletStep.kind === "pending"
        ? "requested"
        : check.claimed
          ? "claimed"
          : null;
  const settled = quote === null ? 0 : quote.expires_at * 1000 + SETTLE_MS;
  const now = useNow(status === "waiting" ? Infinity : unseen !== null ? settled : 0);
  const settling = unseen !== null && now < settled;
  const { claimed } = check;
  const inFlight =
    status === "seen" ||
    status === "confirming" ||
    (txHash !== null && (status === "loading" || status === "waiting")) ||
    (claimed && status === "waiting") ||
    settling;

  const callbacks = useRef({ onSuccess, onExpire, onChange, onSent });
  const state = useRef<CheckoutChange>({ status, quote, error, txHash, inFlight, claimed });
  useIsomorphicLayoutEffect(() => {
    callbacks.current = { onSuccess, onExpire, onChange, onSent };
    state.current = { status, quote, error, txHash, inFlight, claimed };
  });
  // Once per status or payment change, not on every poll; before the browser paints it, so that a
  // host that changes with it does so in the same frame.
  useIsomorphicLayoutEffect(() => {
    callbacks.current.onChange?.(state.current);
  }, [status, txHash, inFlight, claimed]);
  const notify = (kind: "success" | "expire", quote: ClientQuote) => {
    const key = `${quote.id}:${kind}`;
    if (!notified.current.has(key)) {
      notified.current.add(key);
      (kind === "success" ? callbacks.current.onSuccess : callbacks.current.onExpire)?.(quote);
    }
  };
  // Alone, the checkout asks the payer before it gives an unseen payment up.
  const expired = closed && (embedded ? !settling : unseen === null);
  useEffect(() => {
    if (quote !== null && status === "credited") {
      notify("success", quote);
    } else if (quote !== null && expired) {
      notify("expire", quote);
    }
  });

  // Until the service sees the payment, the wallet that sent it tells whether it still can arrive.
  const wallet = sent?.wallet ?? walletClient;
  const tracked = status === "waiting" || closed ? txHash : null;
  useEffect(() => {
    const quote = state.current.quote;
    if (tracked === null || wallet === undefined || quote === null) {
      return;
    }
    const controller = new AbortController();
    trackPayment(wallet, quote, tracked, { signal: controller.signal }).then(
      (outcome) => {
        if (controller.signal.aborted) {
          return;
        }
        if (outcome.status === "failed") {
          setFailed({ hash: tracked, reason: outcome.reason });
        } else if (outcome.hash !== tracked) {
          // Sped up in the wallet: the payment is now this transaction.
          setSent({ hash: outcome.hash, wallet });
          submitTransaction({ apiBase, clientSecret, transactionHash: outcome.hash }).catch(() => undefined);
        }
      },
      () => undefined,
    );
    return () => controller.abort();
  }, [tracked, wallet, apiBase, clientSecret]);

  return (
    <>
      {status === "loading" && (
        <div className="pp-skeleton" aria-hidden="true">
          <span className="pp-skeleton__line" />
          <span className="pp-skeleton__line" />
        </div>
      )}
      {quote !== null && (
        <div className="pp-summary">
          <p className="pp-summary__amount">
            <AssetIcon asset={quote.asset} size={20} />
            {formatTokenAmount(quote)} {quote.asset.toUpperCase()}
          </p>
          <p className="pp-summary__meta">
            {formatAmount(quote)} ·{" "}
            <span className="pp-summary__network">
              <NetworkIcon chainId={quote.chain_id} size={16} />
              {networkName(quote.chain_id)}
            </span>
            {!quote.livemode && <> · <span className="pp-summary__test-mode">Test mode</span></>}
          </p>
        </div>
      )}
      <StatusLine
        status={status}
        quote={quote}
        now={now}
        error={error}
        reconnecting={reconnecting ?? false}
        sent={txHash !== null}
        unseen={unseen}
        settling={settling}
      />
      {(status === "waiting" || closed) && failure !== null && (
        <p className="pp-failure" role="alert">
          {failure.reason === "reverted"
            ? "Your transaction failed on chain, so no payment was made."
            : "Your transaction was replaced or canceled, so no payment was made."}
        </p>
      )}
      {lastHash !== null && quote !== null && <Transaction hash={lastHash} chainId={quote.chain_id} />}
      {/* Once a payment is sent, nothing offers to pay again: paying again would pay twice. */}
      {status === "waiting" && quote !== null && txHash === null && (
        <PaymentOptions
          quote={quote}
          buttonText={buttonText}
          walletClient={walletClient}
          walletStep={walletStep}
          onWalletStep={setWalletStep}
          onSent={(hash, wallet) => {
            setSent({ hash, wallet });
            refresh();
            // Even once unmounted: the latest callback, in the same update that shows it as sent.
            callbacks.current.onSent?.(hash, quote);
          }}
          onWalletError={onWalletError}
          check={<PaymentCheck check={check} />}
        />
      )}
      {status === "waiting" && txHash !== null && (
        <div className="pp-check">
          <p className="pp-check__notice">{SENT_NOTICE}</p>
        </div>
      )}
      {closed && quote !== null && (
        <div className="pp-check">
          <p className="pp-check__notice">{unseen === null ? CLOSED_NOTICE : unseenNotice(unseen, settling)}</p>
          {unseen !== null && !settling && !embedded && onExpire !== undefined && (
            <button type="button" className="pp-button pp-button--secondary" onClick={() => notify("expire", quote)}>
              <span>Start a new payment</span>
            </button>
          )}
        </div>
      )}
    </>
  );
}

const SENT_NOTICE = "A sent payment usually shows here within a minute. Do not pay again.";

/** Beside any offer of a new payment: the page may not know of one, after a reload for example. */
const CLOSED_NOTICE = "If you already paid, do not pay again: an eligible payment is still credited.";

/**
 * What a payer whose payment has not shown when the quote closed must know. The service prices an
 * eligible payment by its block's time, which the page does not know: in the window at the quoted
 * price, later at the market rate, and only the first kind shows on the quote.
 */
function unseenNotice(unseen: Unseen, settling: boolean): string {
  switch (unseen) {
    case "sent":
      return settling
        ? "Do not pay again. An eligible payment gets the quoted price if it was mined before the quote closed, else the market rate; then it does not show here, so check your balance."
        : "Before paying again, check your balance and the transaction: if it confirms, it can still be credited, and a new payment pays twice. If it is stuck, contact support with the transaction hash.";
    case "requested":
      return settling
        ? "Reject the request in your wallet, or finish it there. If you approve it now, it may miss the quoted price: an eligible payment is then credited at the market rate and does not show here."
        : "Before paying again, reject the request in your wallet. If you already approved it, check your balance first: a new payment pays twice.";
    case "claimed":
      return settling
        ? "If you paid, do not pay again: an eligible payment gets the quoted price if the exact amount was mined before the quote closed, else the market rate. If you have not paid, do not send funds."
        : "If you paid, check your balance or contact support with your transaction before paying again: a new payment pays twice.";
  }
}

/** The service takes at most three checks per quote in 24 hours, 15 seconds apart, and ignores more. */
const MAX_CHECKS = 3;
const CHECK_SPACING_MS = 15_000;

interface PaymentCheckState {
  /** Whether the payer said they paid. The page cannot know: it only stops asking for a payment. */
  claimed: boolean;
  step: "idle" | "sending" | "checking" | "failed";
  disabled: boolean;
  run: () => void;
}

/** Asks the service to look for a payment now; kept across payment methods and the quote's expiry. */
function usePaymentCheck(clientSecret: string, apiBase: string): PaymentCheckState {
  const [claimed, setClaimed] = useState(false);
  const [checks, setChecks] = useState(0);
  const [step, setStep] = useState<PaymentCheckState["step"]>("idle");
  const [spacing, setSpacing] = useState(false);
  useEffect(() => {
    if (!spacing) {
      return;
    }
    const timer = setTimeout(() => setSpacing(false), CHECK_SPACING_MS);
    return () => clearTimeout(timer);
  }, [spacing]);

  const run = () => {
    setClaimed(true);
    setStep("sending");
    setSpacing(true);
    checkQuote({ apiBase, clientSecret }).then(
      () => {
        setChecks((each) => each + 1);
        setStep("checking");
      },
      // Not received: it does not count against the quote's checks.
      () => setStep("failed"),
    );
  };
  return { claimed, step, disabled: spacing || checks >= MAX_CHECKS, run };
}

/**
 * While waiting: a way to have the service look now for a payment sent by address or QR code, which
 * gives the page no transaction, and that it shows on its own. A check only speeds up finding the
 * payment; the status line alone says whether it was found.
 */
function PaymentCheck({ check: { step, disabled, run } }: { check: PaymentCheckState }) {
  return (
    <div className="pp-check">
      <button type="button" className="pp-button pp-button--secondary" disabled={disabled} onClick={run}>
        <span>I&apos;ve paid — check now</span>
      </button>
      <p className="pp-message" data-tone={step === "failed" ? "danger" : undefined} aria-live="polite">
        {step === "sending" || step === "checking"
          ? "Checking for your payment…"
          : step === "failed"
            ? "Could not check for your payment. Try again in a moment."
            : ""}
      </p>
      <p className="pp-check__notice">{SENT_NOTICE}</p>
    </div>
  );
}

function StatusLine({
  status,
  quote,
  now,
  error,
  reconnecting,
  sent,
  unseen,
  settling,
}: {
  status: CheckoutStatus;
  quote: ClientQuote | null;
  now: number;
  error: CheckoutState["error"];
  reconnecting: boolean;
  sent: boolean;
  /** What may still pay the closed quote; `settling` while it is waited for. */
  unseen: Unseen | null;
  settling: boolean;
}) {
  const tone: "neutral" | "success" | "danger" =
    status === "credited"
      ? "success"
      : unseen === null && ["rejected", "reversed", "expired", "canceled", "error"].includes(status)
        ? "danger"
        : "neutral";
  return (
    <div className="pp-status" data-tone={tone}>
      <span className="pp-status__text" role="status" aria-live="polite">
        {/* One plain line while in progress; a mark only for its outcome, which arrives with its
            own text (a new line, by its tone) rather than moving the text already there. */}
        <span className="pp-status__line" key={tone}>
          {tone !== "neutral" && (
            <span className="pp-status__icon">
              <ToneGlyph tone={tone} />
            </span>
          )}
          <span>
            {unseen !== null
              ? unseenMessage(status, unseen, settling)
              : status === "waiting" && sent
                ? "Sent, waiting for confirmation"
                : statusMessage(status, quote, error?.code)}
            {(reconnecting || error !== null) && status !== "error" && " (reconnecting…)"}
          </span>
        </span>
      </span>
      {status === "waiting" && quote !== null && (
        <span className="pp-status__countdown" role="timer" aria-label="Time left to pay">
          {formatCountdown(quote.expires_at, now)}
        </span>
      )}
    </div>
  );
}

function unseenMessage(status: CheckoutStatus, unseen: Unseen, settling: boolean): string {
  if (unseen === "sent") {
    return settling ? "Payment sent, waiting for it to show." : "Payment sent, but it has not shown here.";
  }
  const closed = status === "canceled" ? "Quote canceled." : "Quote expired.";
  if (unseen === "requested") {
    return settling ? `${closed} A request is still open in your wallet.` : `${closed} Your wallet has not answered.`;
  }
  return settling ? `${closed} Your payment has not shown here yet.` : `${closed} No payment has shown here.`;
}

function statusMessage(
  status: CheckoutStatus,
  quote: ClientQuote | null,
  code: CheckoutErrorCode | undefined,
): string {
  switch (status) {
    case "loading":
      return "Loading payment details…";
    case "waiting":
      return "Waiting for your payment";
    case "seen":
      return seenMessage(quote);
    case "confirming":
      return "Confirmed on chain, crediting…";
    case "credited":
      return creditedMessage(quote);
    case "rejected":
      return "This payment cannot be credited. Contact support with your transaction.";
    case "reversed":
      return "Payment reversed: a chain reorganization replaced it and its credit was removed. Check your wallet.";
    case "expired":
      return "Quote expired. Do not send funds.";
    case "canceled":
      return "Quote canceled. Do not send funds.";
    case "error":
      return code === "address_mismatch"
        ? "This payment address could not be verified. Do not send funds; contact support."
        : "This payment link is not valid.";
  }
}

function seenMessage(quote: ClientQuote | null): string {
  if (quote === null) {
    return "Received, crediting after confirmation";
  }
  const wait = formatWait(quote.typical_credit_seconds);
  return quote.confirmations === null
    ? `Received, crediting in ${wait}`
    : `Received, ${quote.confirmations} confirmation${quote.confirmations === 1 ? "" : "s"}. Crediting in ${wait}`;
}

/** When the payment was valued at the market price, what was credited and the quote it missed. */
function creditedMessage(quote: ClientQuote | null): string {
  if (quote?.amount_credited == null || quote.amount_credited === quote.amount) {
    return "Payment credited";
  }
  const credited = formatMinorAmount(quote, quote.amount_credited);
  if (quote.amount_credited < quote.amount) {
    return `Payment credited: ${credited} of ${formatAmount(quote)}`;
  }
  return `Payment credited: ${credited} (${formatAmount(quote)} quoted)`;
}

function Transaction({ hash, chainId }: { hash: Hash; chainId: number }) {
  const url = transactionUrl(chainId, hash);
  return (
    <p className="pp-tx">
      <span className="pp-tx__text">
        Transaction sent:{" "}
        {url === undefined ? (
          <span className="pp-tx__hash">{hash}</span>
        ) : (
          <a className="pp-tx__hash" href={url} target="_blank" rel="noreferrer">
            {hash}
            <ExternalGlyph />
          </a>
        )}
      </span>
      <CopyButton value={hash} label="transaction hash" />
    </p>
  );
}

function PaymentOptions({
  quote,
  buttonText,
  walletClient,
  onSent,
  onWalletError,
  walletStep,
  onWalletStep,
  check,
}: {
  quote: ClientQuote;
  buttonText: string | undefined;
  walletClient: WalletClient | undefined;
  walletStep: WalletStep;
  onWalletStep: (step: WalletStep) => void;
  onSent: (hash: Hash, wallet: WalletClient | EthereumProvider) => void;
  onWalletError: CheckoutProps["onWalletError"];
  /** "I've paid", placed after what a payer needs to pay. */
  check: ReactNode;
}) {
  const [selectedMethod, setMethod] = useState<Method | null>(null);
  const wallets = useWallets(walletClient);
  const [touch] = useState(isTouchDevice);
  // A wallet can announce itself late: the first view follows it until the payer picks or uses one.
  const method = selectedMethod ?? (wallets.length > 0 ? "wallet" : touch ? "manual" : "qr");
  const keep = () => setMethod((chosen) => chosen ?? method);
  const id = useId();
  const tabs = useRef<(HTMLButtonElement | null)[]>([]);
  const amount = `${formatTokenAmount(quote)} ${quote.asset.toUpperCase()}`;

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = METHODS.findIndex((m) => m.id === method);
    const next =
      event.key === "ArrowRight"
        ? (index + 1) % METHODS.length
        : event.key === "ArrowLeft"
          ? (index - 1 + METHODS.length) % METHODS.length
          : event.key === "Home"
            ? 0
            : event.key === "End"
              ? METHODS.length - 1
              : null;
    const target = next === null ? undefined : METHODS[next];
    if (next !== null && target !== undefined) {
      event.preventDefault();
      setMethod(target.id);
      tabs.current[next]?.focus();
    }
  };

  return (
    <>
      <p className="pp-notice">
        Send <strong>exactly {amount}</strong>, on chain by {new Date(quote.expires_at * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}, for this price. Any other
        eligible payment is credited at the market rate.
      </p>
      <div className="pp-tabs" role="tablist" aria-label="Payment method" onKeyDown={onKeyDown} onFocus={keep}>
        {METHODS.map((m, index) => (
          <button
            key={m.id}
            ref={(element) => {
              tabs.current[index] = element;
            }}
            type="button"
            role="tab"
            className="pp-tabs__tab"
            id={`${id}-tab-${m.id}`}
            aria-label={m.id === "wallet" ? "Browser wallet" : m.id === "manual" ? "Manual transfer" : m.label}
            aria-selected={method === m.id}
            aria-controls={`${id}-panel-${m.id}`}
            tabIndex={method === m.id ? 0 : -1}
            onClick={() => setMethod(m.id)}
          >
            {m.label}
          </button>
        ))}
      </div>
      <div
        className="pp-tabs__panel"
        role="tabpanel"
        id={`${id}-panel-${method}`}
        aria-labelledby={`${id}-tab-${method}`}
        tabIndex={0}
        onFocus={keep}
        onPointerDown={keep}
      >
        {method === "wallet" && (
          <WalletPanel
            quote={quote}
            buttonText={buttonText}
            wallets={wallets}
            named={walletClient === undefined}
            step={walletStep}
            onStep={onWalletStep}
            onSent={onSent}
            onWalletError={onWalletError}
          />
        )}
        {method === "qr" && (
          <>
            <div className="pp-qr">
              <QrCode value={quote.payment_uri} label={`Payment request for ${amount}`} />
              <p className="pp-qr__caption">Scan with your wallet app.</p>
            </div>
            {/* For a wallet that does not read the request, or only its address. */}
            <dl className="pp-fields">
              <TransferFields quote={quote} />
            </dl>
          </>
        )}
        {method === "manual" && <ManualPanel quote={quote} check={check} />}
      </div>
      {method !== "manual" && check}
    </>
  );
}

type WalletStep =
  | { kind: "idle" }
  | { kind: "pending"; wallet: string }
  | { kind: "failed"; message: string };

function WalletPanel({
  quote,
  buttonText,
  wallets,
  named,
  step,
  onStep,
  onSent,
  onWalletError,
}: {
  quote: ClientQuote;
  wallets: WalletChoice[];
  buttonText: string | undefined;
  /** Whether each button names its wallet: not for the page's own wallet client. */
  named: boolean;
  /** `pending` from when a wallet is asked to pay until it answers. */
  step: WalletStep;
  onStep: (step: WalletStep) => void;
  onSent: (hash: Hash, wallet: WalletClient | EthereumProvider) => void;
  onWalletError: CheckoutProps["onWalletError"];
}) {
  const pay = async ({ name, wallet }: WalletChoice) => {
    onStep({ kind: "pending", wallet: name });
    try {
      // The checkout then follows the payment in place of this panel.
      onSent(await payWithWallet(wallet, quote), wallet);
      onStep({ kind: "idle" });
    } catch (error) {
      onStep({
        kind: "failed",
        message: error instanceof WalletError ? error.message : "The payment could not be sent",
      });
      if (error instanceof WalletError) {
        onWalletError?.(error, wallet);
      }
    }
  };

  if (wallets.length === 0) {
    return (
      <p className="pp-message">
        Install a browser wallet to pay here.
      </p>
    );
  }
  return (
    <div className="pp-wallets">
      {wallets.map((choice) => (
        <button
          key={choice.id}
          type="button"
          className="pp-button"
          disabled={step.kind === "pending"}
          onClick={() => void pay(choice)}
        >
          {choice.icon !== "" && <img className="pp-button__icon" src={choice.icon} alt="" />}
          {buttonText === undefined ? (
            <span>Pay with {choice.name}</span>
          ) : (
            <>
              <span>{buttonText}</span>
              {named && (
                <>
                  {" "}
                  <span className="pp-button__detail">{choice.name}</span>
                </>
              )}
            </>
          )}
        </button>
      ))}
      <p
        className="pp-message"
        data-tone={step.kind === "failed" ? "danger" : undefined}
        aria-live="polite"
      >
        {step.kind === "pending" && `Confirm the payment in ${step.wallet}…`}
        {step.kind === "failed" && step.message}
      </p>
    </div>
  );
}

/** Where to send, and how much. */
function TransferFields({ quote }: { quote: ClientQuote }) {
  return (
    <>
      <Field label="Send to address" value={quote.address} copy />
      <Field label="Exact amount" value={`${formatTokenAmount(quote)} ${quote.asset.toUpperCase()}`} copy={tokenAmount(quote)} />
    </>
  );
}

/** What to send, then `check`, on a small phone's first screen, then the contract to verify. */
function ManualPanel({ quote, check }: { quote: ClientQuote; check: ReactNode }) {
  const token = quoteTransfer(quote).token;
  return (
    <>
      <dl className="pp-fields">
        <TransferFields quote={quote} />
        <Field label="Network" value={`${networkName(quote.chain_id)} (chain ID ${quote.chain_id})`} />
      </dl>
      <p className="pp-message">Exchange withdrawal fees must not reduce the amount received.</p>
      {check}
      <dl className="pp-fields">
        <Field label={`Token (${quote.asset.toUpperCase()}) contract, not the address to send to`} value={token} copy secondary />
      </dl>
    </>
  );
}

/** The current time in milliseconds, updated every second until it reaches `until`. */
function useNow(until: number): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (Date.now() >= until) {
      // Already past: `now` may still be older than `until`.
      const timer = setTimeout(() => setNow(Date.now()), 0);
      return () => clearTimeout(timer);
    }
    const timer = setInterval(() => {
      const time = Date.now();
      setNow(time);
      if (time >= until) {
        clearInterval(timer);
      }
    }, 1000);
    return () => clearInterval(timer);
  }, [until]);
  return now;
}
