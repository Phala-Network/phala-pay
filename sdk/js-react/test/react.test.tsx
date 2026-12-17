import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { userEvent } from "@testing-library/user-event";
import { createWalletClient, custom } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Checkout, type CheckoutChange } from "../src/index.js";
import type { ClientQuote, WalletError } from "../../js/src/index.js";
import { ADDRESS, API_BASE, CLIENT_SECRET, QUOTE_ID, TOKEN, browserWallet, quote, shownValue } from "./fixtures.js";

const NOW = (quote().expires_at - 14 * 60 - 32) * 1000;
let served: ClientQuote;

beforeEach(() => {
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  vi.useFakeTimers({ now: NOW, shouldAdvanceTime: true });
  served = quote();
  vi.stubGlobal("fetch", () => Promise.resolve(Response.json(served)));
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

async function renderCheckout(props: Partial<Parameters<typeof Checkout>[0]> = {}) {
  const view = render(
    <Checkout
      clientSecret={CLIENT_SECRET}
      expectedAddress={ADDRESS}
      apiBase={API_BASE}
      pollInterval={1000}
      {...props}
    />,
  );
  // Quote readiness does not imply wallet readiness: discovery runs in a child effect.
  await screen.findByText("Waiting for your payment");
  return view;
}

it("shows neutral reconnecting while preserving checkout details for a three-minute outage", async () => {
  let online = true;
  vi.stubGlobal("fetch", () => online ? Promise.resolve(Response.json(served)) : Promise.resolve(new Response("Bad Gateway", { status: 502 })));
  const { container } = await renderCheckout();
  fireEvent.click(screen.getByRole("tab", { name: "Manual transfer" }));
  const address = container.querySelector(".pp-fields")?.textContent;
  expect(address).toContain(ADDRESS);
  online = false;
  await act(() => vi.advanceTimersByTimeAsync(180000));
  expect(screen.getByRole("status").textContent).toContain("reconnecting…");
  expect(container.querySelector(".pp-status")?.getAttribute("data-tone")).toBe("neutral");
  expect(container.querySelector(".pp-fields")?.textContent).toBe(address);
  online = true;
  await act(() => vi.advanceTimersByTimeAsync(30000));
  expect(screen.getByRole("status").textContent).not.toContain("reconnecting");
});

async function poll() {
  await act(() => vi.advanceTimersByTimeAsync(1000));
}

it("surfaces the existing error message and stops after three non-retryable 4xx responses", async () => {
  const fetch = vi.fn(() => Promise.resolve(new Response("{}", { status: 401 })));
  vi.stubGlobal("fetch", fetch);
  render(<Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} pollInterval={1000} />);
  await act(() => vi.advanceTimersByTimeAsync(6000));
  expect(screen.getByText("This payment link is not valid.")).toBeDefined();
  expect(fetch).toHaveBeenCalledTimes(3);
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(fetch).toHaveBeenCalledTimes(3);
});

describe("Checkout", () => {
  it("aborts a hung status read on unmount", () => {
    let signal: AbortSignal | null | undefined;
    vi.stubGlobal("fetch", (_: RequestInfo | URL, init?: RequestInit) => {
      signal = init?.signal;
      return new Promise((_, reject) => signal?.addEventListener("abort", () => reject(new DOMException("unmounted", "AbortError"))));
    });
    const { unmount } = render(<Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} />);
    unmount();
    expect(signal?.aborted).toBe(true);
  });

  it("states the exact amount, the network, and the time left", async () => {
    await renderCheckout();
    expect(screen.getByText("100.502512562814070352 PHA")).toBeDefined();
    expect(screen.getByText(/^\$25\.00 ·/).textContent).toContain("Sepolia");
    expect(screen.getByText(/Test mode/)).toBeDefined();
    expect(screen.getByText(/exactly 100.502512562814070352 PHA/)).toBeDefined();
    expect(screen.getByLabelText("Time left to pay").textContent).toBe("14:32");
    expect(screen.getByRole("status").getAttribute("aria-live")).toBe("polite");
  });

  it("offers the three payment methods as keyboard-operable tabs", async () => {
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout();
    const tabs = screen.getAllByRole("tab");
    expect(tabs.map((t) => t.textContent)).toEqual(["Wallet", "QR code", "Manual"]);
    await user.click(screen.getByRole("tab", { name: "Browser wallet" }));
    expect(screen.getByRole("tabpanel").textContent).toMatch(/Install a browser wallet/);

    tabs[0]?.focus();
    await user.keyboard("{ArrowRight}");
    expect(document.activeElement).toBe(screen.getByRole("tab", { name: "QR code" }));
    const qr = within(screen.getByRole("tabpanel")).getByRole("img");
    expect(qr.getAttribute("aria-label")).toBe("Payment request for 100.502512562814070352 PHA");
    // The finder pattern starts after a quiet zone of four modules.
    expect(qr.querySelector("path")?.getAttribute("d")).toMatch(/^M4 4h1v1h-1z/);

    await user.keyboard("{End}");
    const manual = screen.getByRole("tabpanel");
    expect(within(manual).getByText(shownValue(ADDRESS))).toBeDefined();
    expect(within(manual).getByText(shownValue(TOKEN))).toBeDefined();
    expect(within(manual).getByText("Sepolia (chain ID 11155111)")).toBeDefined();
    expect(within(manual).getByText("100.502512562814070352 PHA")).toBeDefined();
  });

  it("defaults to QR without a browser wallet and keeps the wallet tab available", async () => {
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout();
    expect(screen.getByRole("tab", { name: "QR code" }).getAttribute("aria-selected")).toBe("true");
    expect(within(screen.getByRole("tabpanel")).getByRole("img")).toBeDefined();
    await user.click(screen.getByRole("tab", { name: "Browser wallet" }));
    expect(screen.getByRole("tabpanel").textContent).toBe("Install a browser wallet to pay here.");
    // Discovery stays active across tabs, without overriding the payer's choice.
    const { provider } = browserWallet(`0x${"ab".repeat(32)}`);
    act(() => {
      window.dispatchEvent(new CustomEvent("eip6963:announceProvider", {
        detail: { info: { uuid: "late", name: "Late wallet", icon: "", rdns: "wallet.test" }, provider },
      }));
    });
    expect(screen.getByRole("tab", { name: "Browser wallet" }).getAttribute("aria-selected")).toBe("true");
    expect(await screen.findByRole("button", { name: "Pay with Late wallet" })).toBeDefined();
  });

  it("copies the address and the exact amount", async () => {
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    await renderCheckout();
    await user.click(screen.getByRole("tab", { name: "Manual transfer" }));
    // The address and amount to send first; the token contract last, named as not the address.
    expect(screen.getAllByRole("term").map((term) => term.textContent)).toEqual([
      "Send to address",
      "Exact amount",
      "Network",
      expect.stringMatching(/^Token \(\w+\) contract, not the address to send to$/),
    ]);
    // In full, in groups of four after 0x, which copy without spaces.
    const groups = screen.getByText(shownValue(ADDRESS)).querySelectorAll(".pp-field__group");
    expect([...groups].map((group) => group.textContent)).toEqual(["0x1111", ...Array<string>(9).fill("1111")]);
    await user.click(screen.getByRole("button", { name: "Copy Send to address" }));
    await user.click(screen.getByRole("button", { name: "Copy Exact amount" }));
    expect(writeText.mock.calls).toEqual([[ADDRESS], ["100.502512562814070352"]]);
    expect(screen.getAllByText("Copied")).toHaveLength(2);
  });

  it("follows the payment to credited, hides the payment options, and calls onSuccess once", async () => {
    const onSuccess = vi.fn();
    await renderCheckout({ onSuccess });

    served = quote({ payment_status: "seen", confirmations: 2 });
    await poll();
    expect(screen.getByRole("status").textContent).toBe(
      "Received, 2 confirmations. Crediting in about 30 seconds",
    );
    expect(screen.queryByRole("tablist")).toBeNull();

    served = quote({ status: "complete", payment_status: "credited", amount_credited: 2500 });
    await poll();
    await poll();
    expect(screen.getByRole("status").textContent).toBe("Payment credited");
    expect(onSuccess).toHaveBeenCalledTimes(1);
    expect(onSuccess).toHaveBeenCalledWith(served);
  });

  it.each([
    [300, "Received, 1 confirmation. Crediting in about 5 minutes"],
    [900, "Received, 1 confirmation. Crediting in about 15 minutes"],
  ])("tells the payer the typical wait of the quote's confirmation (%i s)", async (seconds, message) => {
    served = quote({ typical_credit_seconds: seconds });
    await renderCheckout();
    served = quote({ typical_credit_seconds: seconds, payment_status: "seen", confirmations: 1 });
    await poll();
    expect(screen.getByRole("status").textContent).toBe(message);
  });

  it.each([
    [1000, "Payment credited: $10.00 of $25.00"],
    [3000, "Payment credited: $30.00 ($25.00 quoted)"],
  ])("states what a market-priced payment credited and passes it to onSuccess (%i)", async (credited, message) => {
    const onSuccess = vi.fn<(quote: ClientQuote) => void>();
    await renderCheckout({ onSuccess });
    served = quote({ payment_status: "credited", amount_credited: credited });
    await poll();
    expect(screen.getByRole("status").textContent).toBe(message);
    expect(onSuccess).toHaveBeenCalledWith(expect.objectContaining({ amount: 2500, amount_credited: credited }));
  });

  it("calls onChange once per status change, not on every poll", async () => {
    const onChange = vi.fn<(state: CheckoutChange) => void>();
    await renderCheckout({ onChange });

    served = quote({ payment_status: "seen", confirmations: 2 });
    await poll();
    served = quote({ payment_status: "seen", confirmations: 3 });
    await poll();
    served = quote({ payment_status: "confirming" });
    await poll();

    const statuses = onChange.mock.calls.map(([state]) => state.status);
    expect(statuses.filter((status) => status !== "loading")).toEqual(["waiting", "seen", "confirming"]);
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ quote: served, error: null }));
  });

  it("tells the payer not to pay after expiry, and calls onExpire", async () => {
    const onExpire = vi.fn();
    await renderCheckout({ onExpire });
    vi.setSystemTime(quote().expires_at * 1000);
    await poll();
    expect(screen.getByRole("status").textContent).toMatch(/expired. Do not send funds/);
    expect(screen.queryByText(shownValue(ADDRESS))).toBeNull();
    expect(onExpire).toHaveBeenCalledTimes(1);
  });

  it("sets the theme without inline styles", async () => {
    const { container } = await renderCheckout({ appearance: { theme: "dark" } });
    expect(container.querySelector(".pp-root")?.getAttribute("data-theme")).toBe("dark");
    expect(container.querySelector("style, [style]")).toBeNull();
  });

  it("notifies expiry and later credit once each for the same quote", async () => {
    const onExpire = vi.fn();
    const onSuccess = vi.fn();
    await renderCheckout({ onExpire, onSuccess });
    vi.setSystemTime(served.expires_at * 1000);
    await poll();
    expect(screen.getByRole("status").textContent).toMatch(/expired/);
    expect(onExpire).toHaveBeenCalledTimes(1);
    await poll();
    served = quote({ payment_status: "credited", amount_credited: 2500 });
    await poll();
    expect(screen.getByRole("status").textContent).toMatch(/Payment credited/);
    expect(onSuccess).toHaveBeenCalledExactlyOnceWith(served);
    expect(onExpire).toHaveBeenCalledTimes(1);
    await poll();
    expect(onSuccess).toHaveBeenCalledTimes(1);
  });

  it("follows a sent wallet payment without offering to pay again, and reports its hash", async () => {
    const hash = `0x${"ab".repeat(32)}`;
    vi.stubGlobal("ethereum", browserWallet(hash).provider);
    const onChange = vi.fn<(state: CheckoutChange) => void>();
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout({ onChange });
    await user.click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
    const link = await screen.findByRole("link", { name: hash });
    expect(link.getAttribute("href")).toBe(`https://sepolia.etherscan.io/tx/${hash}`);
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "waiting", txHash: hash }));

    // Still `waiting` until the service sees the transaction: nothing to pay with any more.
    await poll();
    expect(screen.getByRole("status").textContent).toBe("Sent, waiting for confirmation");
    expect(screen.queryByRole("tablist")).toBeNull();
    expect(screen.queryByRole("button", { name: /^Pay with/ })).toBeNull();

    served = quote({ status: "complete", payment_status: "credited", amount_credited: 2500 });
    await poll();
    expect(screen.getByRole("status").textContent).toBe("Payment credited");
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "credited", txHash: hash }));
  });

  it("resumes a sent payment from txHash instead of offering to pay again", async () => {
    const hash = `0x${"ab".repeat(32)}`;
    const onChange = vi.fn<(state: CheckoutChange) => void>();
    render(
      <Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} txHash={hash} onChange={onChange} />,
    );
    expect(await screen.findByText("Sent, waiting for confirmation")).toBeDefined();
    expect(screen.getByRole("link", { name: hash })).toBeDefined();
    expect(screen.queryByRole("tablist")).toBeNull();
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "waiting", txHash: hash }));
  });

  it("pays with the page's own wallet client instead of discovered wallets", async () => {
    const hash = `0x${"cd".repeat(32)}`;
    const { provider, methods } = browserWallet(hash);
    vi.stubGlobal("ethereum", provider);
    const walletClient = createWalletClient({ account: ADDRESS, transport: custom(provider) });
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout({ walletClient });
    const panel = screen.getByRole("tabpanel");
    expect(within(panel).getAllByRole("button").map((b) => b.textContent)).toEqual([
      "Pay with your wallet",
    ]);
    await user.click(within(panel).getByRole("button", { name: "Pay with your wallet" }));
    await screen.findByRole("link", { name: hash });
    expect(methods).not.toContain("eth_requestAccounts");
  });

  it("sends nothing from a wallet holding too little, says so, and reports it to the page", async () => {
    const { provider, methods } = browserWallet(`0x${"ef".repeat(32)}`, 10n ** 18n);
    vi.stubGlobal("ethereum", provider);
    const errors: [WalletError, unknown][] = [];
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout({ onWalletError: (error, wallet) => errors.push([error, wallet]) });
    await user.click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
    await screen.findByText(
      "Your wallet holds 1 PHA, less than the 100.502512562814070352 PHA to pay. Nothing was sent.",
    );
    // With the wallet that tried, so the page funds that one.
    expect(errors.map(([error, wallet]) => [error.code, wallet])).toEqual([["insufficient_balance", provider]]);
    expect(methods).not.toContain("eth_sendTransaction");
  });
});

describe("Checkout payment check", () => {
  const CHECK_URL = `${API_BASE}/v1/quotes/${QUOTE_ID}/check?client_secret=${CLIENT_SECRET}`;
  const NOTICE = "A sent payment usually shows here within a minute. Do not pay again.";
  let checks: string[];
  let checkStatus: number;

  beforeEach(() => {
    checks = [];
    checkStatus = 202;
    vi.stubGlobal("fetch", (input: URL | string, init?: { method?: string }) => {
      if (init?.method !== "POST") {
        return Promise.resolve(Response.json(served));
      }
      checks.push(input.toString());
      return Promise.resolve(Response.json({ object: "quote_check", status: "received" }, { status: checkStatus }));
    });
  });

  function checkButton() {
    return screen.getByRole<HTMLButtonElement>("button", { name: "I've paid — check now" });
  }

  it("warns not to pay again and asks the service to check the quote, claiming nothing", async () => {
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout();
    expect(screen.getByText(NOTICE)).toBeDefined();
    await user.click(checkButton());
    await screen.findByText("Checking for your payment…");
    expect(checks).toEqual([CHECK_URL]);
    // Only the quote's status says whether the payment was found.
    expect(screen.getByRole("status").textContent).toBe("Waiting for your payment");
    expect(screen.getByRole("tablist")).toBeDefined();

    served = quote({ payment_status: "seen", confirmations: 1 });
    await poll();
    expect(screen.queryByRole("button", { name: "I've paid — check now" })).toBeNull();
    expect(screen.queryByText(NOTICE)).toBeNull();
  });

  it("waits 15 seconds between checks and stops after three, as the service does", async () => {
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout();
    for (let count = 1; count <= 3; count += 1) {
      await user.click(checkButton());
      await screen.findByText("Checking for your payment…");
      expect(checkButton().disabled).toBe(true);
      await act(() => vi.advanceTimersByTimeAsync(14_000));
      expect(checkButton().disabled).toBe(true);
      await act(() => vi.advanceTimersByTimeAsync(1_000));
      expect(checkButton().disabled, `after check ${count}`).toBe(count === 3);
    }
    expect(checks).toHaveLength(3);
  });

  it("does not count a check the service did not receive", async () => {
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout();
    checkStatus = 503;
    await user.click(checkButton());
    await screen.findByText("Could not check for your payment. Try again in a moment.");
    checkStatus = 202;
    for (let count = 1; count <= 3; count += 1) {
      await act(() => vi.advanceTimersByTimeAsync(15_000));
      await user.click(checkButton());
      await screen.findByText("Checking for your payment…");
    }
    await act(() => vi.advanceTimersByTimeAsync(15_000));
    expect(checks).toHaveLength(4);
    expect(checkButton().disabled).toBe(true);
  });

  it("keeps the notice but offers no check once the wallet tab sent the payment", async () => {
    const hash = `0x${"ab".repeat(32)}`;
    render(<Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} txHash={hash} />);
    expect(await screen.findByText(NOTICE)).toBeDefined();
    expect(screen.queryByRole("button", { name: "I've paid — check now" })).toBeNull();
  });

  it("offers no check once the quote expired", async () => {
    served = quote({ status: "expired" });
    render(<Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} />);
    await screen.findByText(/expired/);
    expect(screen.queryByRole("button", { name: "I've paid — check now" })).toBeNull();
    expect(screen.queryByText(NOTICE)).toBeNull();
  });
});
