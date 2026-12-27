"use client";

import { useEffect, useRef, useState } from "react";
import { formatUnits } from "viem";
import {
  networkName,
  paymentOptions,
  samePaymentOption,
  type PaymentOption,
} from "@phala/pay";
import {
  retrieveDepositAddress,
  type ClientDepositAddress,
  type DepositAddressPayment,
} from "@phala/pay";
import { CheckoutError, pollDelay } from "@phala/pay";
import { depositAddressTransfer, type DepositAddressDetails } from "@phala/pay";
import { rootProps, type Appearance } from "./appearance.js";
import { Field } from "./Field.js";
import { depositLimits } from "./limits.js";
import { PaymentOptionFields } from "./PaymentOptionPicker.js";
import { QrCode } from "./QrCode.js";

export interface DepositAddressProps {
  /** `address` and `networks` from your backend's `POST /v1/deposit_addresses`. */
  depositAddress: DepositAddressDetails;
  /** The network shown first; the first of `networks` by default. */
  chainId?: number | undefined;
  /** The token shown first, for example `pha`; the network's first token by default. */
  asset?: string | undefined;
  /** The chosen token and network, when you control them; compared by chain and asset code. While
   * it matches none of `networks`, no address is shown: only the choice of another. */
  value?: PaymentOption | null | undefined;
  /** Called with the payer's choice of token and network, for example to keep your own "send from
   * your wallet" form on it. */
  onOptionChange?: ((option: PaymentOption) => void) | undefined;
  /**
   * The `client_secret` of the same response. With `apiBase`, the component follows the
   * address's observed payments: received with their confirmations, then credited. Discovery
   * time depends on recent quote/deposit activity; cold addresses use hourly coverage. Display only;
   * credit from your `deposit.credited` webhook.
   */
  clientSecret?: string | undefined;
  /** The service origin, for example `https://pay.example.com`; needed with `clientSecret`. */
  apiBase?: string | undefined;
  /** Milliseconds between payment reads; default 3000. */
  pollInterval?: number | undefined;
  /** Called after the first successful read and once per public-view content change.
   * Unlike Checkout's `onChange`, this does not report loading.
   * Display only; credit from your `deposit.credited` webhook. */
  onChange?: (state: ClientDepositAddress) => void;
  appearance?: Appearance;
  className?: string;
}

/**
 * A customer's persistent deposit address: one address for every supported token on every
 * supported network. The payer picks a token and network; the component shows a QR code of that
 * EIP-681 transfer request, per-transfer limits, and the address to copy, then the token contract to check.
 * Eligible transfers are credited at the market rate; follow them from your backend's
 * `deposit.credited` webhook.
 */
export function DepositAddress({ appearance, className, ...props }: DepositAddressProps) {
  return (
    <div {...rootProps(appearance, className)}>
      <DepositAddressContent {...props} />
    </div>
  );
}

/** The deposit address without its `.pp-root`, for a component that is itself inside one. */
export function DepositAddressContent({
  depositAddress,
  chainId,
  asset,
  value,
  onOptionChange,
  clientSecret,
  apiBase,
  pollInterval,
  onChange,
}: Omit<DepositAddressProps, "appearance" | "className">) {
  const { networks } = depositAddress;
  const { view, reconnecting } = useClientView(clientSecret, apiBase, pollInterval ?? 3000, onChange);
  const payments = view?.payments ?? [];
  const options = paymentOptions(networks);
  const [selected, setSelected] = useState<PaymentOption>(() => ({
    chain_id: chainId ?? networks[0]?.chain_id ?? 0,
    asset: asset ?? "",
  }));
  // Controlled, exactly `value`; else the chosen token on the chosen network, else that network's
  // first token, else the first.
  const option =
    value !== undefined
      ? options.find((each) => samePaymentOption(each, value))
      : (options.find((each) => samePaymentOption(each, selected)) ??
        options.find((each) => each.chain_id === selected.chain_id) ??
        options[0]);
  if (options.length === 0) {
    throw new TypeError("the deposit address takes no token on any network");
  }
  const picker = (
    <PaymentOptionFields
      options={options}
      value={option}
      onChange={({ chain_id, asset }) => {
        setSelected({ chain_id, asset });
        onOptionChange?.({ chain_id, asset });
      }}
    />
  );
  if (option === undefined) {
    return picker;
  }
  const { network, token } = option;
  const { token: contract, to } = depositAddressTransfer(network, token);
  const symbol = token.asset.toUpperCase();
  const name = networkName(network.chain_id);
  const currentToken = view?.networks
    .find((each) => each.chain_id === network.chain_id)?.assets
    ?.find((each) => each.asset === token.asset) ?? token;
  const amount = depositLimits(currentToken) ?? symbol;
  return (
    <>
      {picker}
      <div className="pp-qr">
        <QrCode value={token.payment_uri} label={`Deposit address for ${symbol} on ${name}`} />
      </div>
      <dl className="pp-fields">
        <Field label="Deposit address" value={to} copy />
        <Field label={`Token (${symbol}) contract, not the deposit address`} value={contract} copy secondary />
      </dl>
      <p className="pp-message" role="status">{reconnecting ? "Reconnecting…" : ""}</p>
      {payments.length > 0 && (
        <ul className="pp-payments" aria-live="polite" aria-label="Payments">
          {payments.map((payment) => (
            <li
              className="pp-payments__item"
              key={`${payment.chain_id}:${payment.tx_hash}:${payment.created}`}
              data-tone={paymentTone(payment)}
            >
              <span className="pp-payments__dot" aria-hidden="true" />
              {paymentMessage(payment)}
            </li>
          ))}
        </ul>
      )}
      <p className="pp-message">
        Send {amount} on {name}. Other tokens and networks aren’t credited.{" "}
        Credited at the market rate after confirmation.
      </p>
    </>
  );
}

/** The address's public view, read every `interval` while mounted; `null` without a secret. */
function useClientView(
  clientSecret: string | undefined,
  apiBase: string | undefined,
  interval: number,
  onChange: DepositAddressProps["onChange"],
): { view: ClientDepositAddress | null; reconnecting: boolean } {
  const callback = useRef(onChange);
  useEffect(() => {
    callback.current = onChange;
  });
  const key = clientSecret === undefined || apiBase === undefined ? "" : `${apiBase} ${clientSecret}`;
  const lastView = useRef<{ key: string; serialized: string } | null>(null);
  const [current, setCurrent] = useState<{ key: string; view: ClientDepositAddress | null; reconnecting: boolean }>({
    key: "",
    view: null,
    reconnecting: false,
  });
  useEffect(() => {
    if (clientSecret === undefined || apiBase === undefined) {
      return;
    }
    const controller = new AbortController();
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let failures = 0;
    let inFlight = false;
    let finished = false;
    let lastChanged = Date.now();
    const visibilityDocument = typeof document === "undefined" ? undefined : document;
    const hidden = () => visibilityDocument?.visibilityState === "hidden";
    const load = async () => {
      if (controller.signal.aborted || finished || inFlight || hidden()) {
        return;
      }
      clearTimeout(timer);
      inFlight = true;
      let failure: CheckoutError | null = null;
      let changedView: ClientDepositAddress | undefined;
      try {
        const view = await retrieveDepositAddress({ clientSecret, apiBase, signal: controller.signal });
        failures = 0;
        if (!stopped) {
          const serialized = JSON.stringify(view);
          const previous = lastView.current;
          if (previous === null || previous.key !== key || previous.serialized !== serialized) {
            lastView.current = { key, serialized };
            lastChanged = Date.now();
            changedView = view;
          }
          setCurrent({ key, view, reconnecting: false });
        }
      } catch (error) {
        failures += 1;
        // A secret that is not valid will not become valid: stop, keep showing the address.
        if (error instanceof CheckoutError && error.code === "invalid_client_secret") {
          finished = true;
          if (!stopped) setCurrent((previous) => ({ ...previous, reconnecting: false }));
          return;
        }
        failure = error instanceof CheckoutError ? error : null;
        if (!stopped && (failure === null || failure.code === "service_unavailable" || failure.code === "network_error")) {
          setCurrent((previous) => ({
            key, view: previous.key === key ? previous.view : null, reconnecting: true,
          }));
        }
      } finally {
        inFlight = false;
      }
      if (!stopped && !hidden()) {
        const nextInterval = Date.now() - lastChanged >= 600_000 ? Math.max(interval, 15_000) : interval;
        timer = setTimeout(() => void load(), pollDelay(nextInterval, failures, failure));
      }
      // Notify every observed change, even when React batches multiple polling updates.
      // Consumer callbacks run outside the request catch so they cannot become network errors.
      if (!stopped && changedView !== undefined) {
        try {
          callback.current?.(changedView);
        } catch (error) {
          queueMicrotask(() => { throw error; });
        }
      }
    };
    const visibilityChanged = () => {
      clearTimeout(timer);
      if (visibilityDocument?.visibilityState !== "hidden") {
        lastChanged = Date.now();
        void load();
      }
    };
    visibilityDocument?.addEventListener("visibilitychange", visibilityChanged);
    void load();
    return () => {
      stopped = true;
      controller.abort();
      clearTimeout(timer);
      visibilityDocument?.removeEventListener("visibilitychange", visibilityChanged);
    };
  }, [key, clientSecret, apiBase, interval]);
  // Another address starts without the previous one's view.
  return current.key === key && key !== "" ? current : { view: null, reconnecting: false };
}

function paymentTone({ status }: DepositAddressPayment): "neutral" | "success" | "danger" {
  return status === "credited" ? "success" : status === "rejected" || status === "reversed" ? "danger" : "neutral";
}

function paymentMessage(payment: DepositAddressPayment): string {
  const amount =
    payment.asset === null || payment.decimals === null
      ? "A payment"
      : `${formatUnits(BigInt(payment.amount_atomic), payment.decimals)} ${payment.asset.toUpperCase()}`;
  const on = `on ${networkName(payment.chain_id)}`;
  switch (payment.status) {
    case "seen":
      return payment.confirmations === null
        ? `${amount} received ${on}, crediting shortly`
        : `${amount} received ${on}, ${payment.confirmations} confirmation${payment.confirmations === 1 ? "" : "s"}`;
    case "confirming":
      return `${amount} confirmed ${on}, crediting…`;
    case "credited":
      return `${amount} ${on} credited`;
    case "rejected":
      return `${amount} ${on} cannot be credited. Contact support with your transaction.`;
    case "reversed":
      return `${amount} ${on} was reversed: a chain reorganization replaced it and its credit was removed.`;
  }
}
