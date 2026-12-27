import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { userEvent } from "@testing-library/user-event";
import { createWalletClient, custom } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Checkout, type CheckoutChange } from "../src/index.js";
import type { ClientQuote } from "../../js/src/index.js";
import { ADDRESS, API_BASE, CLIENT_SECRET, QUOTE_ID, TOKEN, browserWallet, quote, shownValue } from "./fixtures.js";

const NOW = (quote().expires_at - 14 * 60 - 32) * 1000;
let served: ClientQuote;
// viem draws its clients' ids, which key its block number cache, from one random buffer: filled
// here, before `Math.random` is mocked, they differ.
createWalletClient({ transport: custom(browserWallet("0x").provider) });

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

/** Runs the effects of the render a `findBy` query just found: outside `act`, React shows a render
 * before it runs its effects, such as the one that calls `onChange`. */
async function flushEffects() {
  await act(() => Promise.resolve());
}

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
    expect(screen.getByText("100.502512562814070352 PHA", { selector: ".pp-summary__amount" })).toBeDefined();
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

  it.each([
    ["another recipient", quote({ address: TOKEN }).payment_uri],
    ["a second recipient", `${quote().payment_uri}&address=${TOKEN}`],
  ])("shows nothing to pay when only the quote's payment_uri names %s", async (_, payment_uri) => {
    served = quote({ payment_uri });
    render(<Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} />);
    await screen.findByText(/This payment address could not be verified. Do not send funds/);
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    expect(screen.queryByLabelText(/^Payment request for/)).toBeNull();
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
    // After a reload, or without "I've paid", the page does not know of a payment.
    expect(screen.getByText(/^If you already paid, do not pay again/)).toBeDefined();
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
    await flushEffects();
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
    await flushEffects();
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
    const errors: [string, unknown][] = [];
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    await renderCheckout({ onWalletError: (error, wallet) => errors.push([error.code, wallet]) });
    await user.click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
    await screen.findByText(
      "Your wallet holds 1 PHA, less than the 100.502512562814070352 PHA to pay. Nothing was sent.",
    );
    // With the wallet that tried, so the page funds that one.
    expect(errors).toEqual([["insufficient_balance", provider]]);
    expect(methods).not.toContain("eth_sendTransaction");
  });
});

it("asks the wallet once until it answers, across the payment methods", async () => {
  const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
  const answers: { approve: (hash: string) => void; reject: (error: Error) => void }[] = [];
  vi.stubGlobal("ethereum", browserWallet(HASH, 10n ** 30n, (method) =>
    method === "eth_sendTransaction"
      ? new Promise<string>((approve, reject) => { answers.push({ approve, reject }); })
      : node(null)(method, undefined)).provider);
  await renderCheckout();
  const pay = () => screen.getByRole<HTMLButtonElement>("button", { name: "Pay with Browser wallet" });
  const lookAway = async () => {
    await user.click(screen.getByRole("tab", { name: "Manual transfer" }));
    await user.click(screen.getByRole("tab", { name: "Browser wallet" }));
  };
  await user.click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
  await vi.waitFor(() => expect(answers).toHaveLength(1));
  await lookAway();
  expect(pay().disabled).toBe(true);
  expect(screen.getByText("Confirm the payment in Browser wallet…")).toBeDefined();
  await user.click(pay());
  expect(answers).toHaveLength(1);

  // Rejected while the payer looks at another method: they can pay again.
  await user.click(screen.getByRole("tab", { name: "Manual transfer" }));
  await act(async () => {
    answers[0]?.reject(Object.assign(new Error("rejected"), { code: 4001 }));
    await vi.advanceTimersByTimeAsync(100);
  });
  await user.click(screen.getByRole("tab", { name: "Browser wallet" }));
  expect(pay().disabled).toBe(false);
  await user.click(pay());
  await vi.waitFor(() => expect(answers).toHaveLength(2));
  await lookAway();
  await act(async () => { answers[1]?.approve(HASH); await vi.advanceTimersByTimeAsync(100); });
  expect(screen.getByRole("status").textContent).toBe("Sent, waiting for confirmation");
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

const HASH = `0x${"ab".repeat(32)}`;
const OTHER_HASH = `0x${"cd".repeat(32)}`;
const word = (address: string) => `0x${address.slice(2).toLowerCase().padStart(64, "0")}`;
const TRANSFER = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

/**
 * The node behind a wallet that sent `HASH`: with `mined`, block 101 holds that transaction or the
 * one that took its place, two blocks deep; without, the node knows no such transaction.
 */
function node(mined: { hash: string; reverted?: boolean; pays?: boolean } | null) {
  const transaction = (hash: string) => ({
    hash, from: ADDRESS, to: TOKEN, nonce: "0x7", value: "0x0", input: hash === HASH ? "0x01" : "0x02", type: "0x2",
    chainId: `0x${quote().chain_id.toString(16)}`, gas: "0x1", transactionIndex: "0x0",
    ...(mined?.hash === hash ? { blockNumber: "0x65", blockHash: OTHER_HASH } : { blockNumber: null, blockHash: null }),
  });
  let blocks = 100;
  return (method: string, params: unknown): unknown => {
    const [first] = params === undefined ? [] : (params as unknown[]);
    switch (method) {
      case "eth_blockNumber":
        return `0x${(blocks += 1).toString(16)}`;
      case "eth_getTransactionByHash":
        return mined === null ? null : transaction(String(first));
      case "eth_getBlockByNumber":
        return { number: "0x65", hash: OTHER_HASH, transactions: mined === null ? [] : [transaction(mined.hash)] };
      case "eth_getTransactionReceipt":
        return first !== mined?.hash || mined === null ? null : {
          transactionHash: mined.hash, blockNumber: "0x65", blockHash: OTHER_HASH, from: ADDRESS, to: TOKEN, type: "0x2",
          status: mined.reverted === true ? "0x0" : "0x1", transactionIndex: "0x0", gasUsed: "0x1", cumulativeGasUsed: "0x1", effectiveGasPrice: "0x1",
          logs: mined.pays === true
            ? [{ address: TOKEN, topics: [TRANSFER, word(ADDRESS), word(ADDRESS)], data: word("0x01"), logIndex: "0x0",
                blockNumber: "0x65", blockHash: OTHER_HASH, transactionHash: mined.hash, transactionIndex: "0x0" }]
            : [],
        };
      default:
        return undefined;
    }
  };
}

describe("Checkout whose quote closes on an unseen payment", () => {
  const user = () => userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
  const SENT = "Payment sent, waiting for it to show.";
  const statusText = () => screen.getByRole("status").textContent;
  const tone = () => document.querySelector(".pp-status")?.getAttribute("data-tone");

  async function pay(chain: ReturnType<typeof node>, props: Partial<Parameters<typeof Checkout>[0]> = {}) {
    vi.stubGlobal("ethereum", browserWallet(HASH, 10n ** 30n, chain).provider);
    await renderCheckout(props);
    await user().click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
    await screen.findByRole("link", { name: HASH });
  }

  async function reach(seconds: number) {
    vi.setSystemTime((quote().expires_at + seconds) * 1000);
    await act(() => vi.advanceTimersByTimeAsync(2000));
  }

  it("follows a sent payment past expiry, then offers a new one with a warning, never by itself", async () => {
    const onExpire = vi.fn();
    const onChange = vi.fn<(state: CheckoutChange) => void>();
    // The wallet returned a hash that no node knows.
    await pay(node(null), { onExpire, onChange });
    await reach(0);
    expect(statusText()).toBe(SENT);
    expect(tone()).toBe("neutral");
    expect(document.body.textContent).not.toMatch(/Do not send funds/);
    expect(screen.queryByRole("button", { name: "Start a new payment" })).toBeNull();
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "expired", txHash: HASH, inFlight: true }));

    await reach(9 * 60);
    expect(statusText()).toBe(SENT);
    await reach(10 * 60);
    expect(statusText()).toBe("Payment sent, but it has not shown here.");
    expect(screen.getByText(/a new payment pays twice/)).toBeDefined();
    expect(screen.getByRole("link", { name: HASH })).toBeDefined();
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "expired", txHash: HASH, inFlight: false }));
    expect(onExpire).not.toHaveBeenCalled();
    await user().click(screen.getByRole("button", { name: "Start a new payment" }));
    expect(onExpire).toHaveBeenCalledTimes(1);
  });

  it("credits a sent payment seen after expiry without ever calling onExpire", async () => {
    const onExpire = vi.fn();
    const onSuccess = vi.fn();
    await pay(node(null), { onExpire, onSuccess });
    await reach(60);
    served = quote({ payment_status: "credited", amount_credited: 2500 });
    await poll();
    expect(statusText()).toBe("Payment credited");
    expect(onSuccess).toHaveBeenCalledTimes(1);
    expect(onExpire).not.toHaveBeenCalled();
  });

  it("follows a payment resumed after expiry from txHash", async () => {
    vi.setSystemTime((quote().expires_at + 60) * 1000);
    render(<Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} txHash={HASH} />);
    expect(await screen.findByText(SENT)).toBeDefined();
  });

  it("offers a new payment when the quote closes between the clock's last tick and the end of the wait", async () => {
    // Without `shouldAdvanceTime`: the clock ticks at NOW + 500 and + 1500, and the wait ends at NOW + 1000.
    vi.useFakeTimers({ now: NOW - 500 });
    render(<Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} pollInterval={100} txHash={HASH} onExpire={vi.fn()} />);
    // Each `act` renders only as it ends: this one starts the clock, at NOW - 500.
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(statusText()).toBe("Sent, waiting for confirmation");
    await act(() => vi.advanceTimersByTimeAsync(1550));
    served = quote({ expires_at: NOW / 1000 + 1 - 10 * 60 });
    await act(() => vi.advanceTimersByTimeAsync(400));
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(statusText()).toBe("Payment sent, but it has not shown here.");
    expect(screen.getByRole("button", { name: "Start a new payment" })).toBeDefined();
  });

  it("offers a new payment when the page passes txHash only after the wait ended", async () => {
    const checkout = (txHash?: string) => (
      <Checkout clientSecret={CLIENT_SECRET} expectedAddress={ADDRESS} apiBase={API_BASE} onExpire={vi.fn()} {...(txHash === undefined ? {} : { txHash })} />
    );
    vi.setSystemTime((quote().expires_at + 60) * 1000);
    const { rerender } = render(checkout());
    await screen.findByText(/expired. Do not send funds/);
    await reach(10 * 60);
    rerender(checkout(HASH));
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(statusText()).toBe("Payment sent, but it has not shown here.");
    expect(screen.getByRole("button", { name: "Start a new payment" })).toBeDefined();
  });

  it.each([
    ["reverted", { hash: HASH, reverted: true }, "Your transaction failed on chain, so no payment was made."],
    ["replaced", { hash: OTHER_HASH }, "Your transaction was replaced or canceled, so no payment was made."],
  ])("offers to pay again once the transaction is %s", async (_, mined, message) => {
    const onChange = vi.fn<(state: CheckoutChange) => void>();
    await pay(node(mined), { onChange });
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(screen.getByRole("alert").textContent).toBe(message);
    expect(screen.getByRole("button", { name: "Pay with Browser wallet" })).toBeDefined();
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "waiting", txHash: null, inFlight: false }));
    // Nothing is on its way, so the quote expires as an unpaid one.
    await reach(0);
    expect(statusText()).toMatch(/expired. Do not send funds/);
  });

  it("follows the transaction that replaced a sped-up payment", async () => {
    const onChange = vi.fn<(state: CheckoutChange) => void>();
    await pay(node({ hash: OTHER_HASH, pays: true }), { onChange });
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(screen.getByRole("link", { name: OTHER_HASH })).toBeDefined();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ txHash: OTHER_HASH, inFlight: true }));
  });

  it.each(["stays there", "returns before the receipt is final"])("does not take another chain's transaction for a replacement when the wallet %s", async (then) => {
    // The other chain holds a transaction of the same sender and nonce; the quote's knows neither.
    const other = node({ hash: OTHER_HASH });
    let away = false;
    let read = 0;
    await pay((method, params) => {
      if (method === "eth_chainId") return away ? "0x1" : undefined;
      if (method === "eth_getBlockByNumber") away = read === 0 || then === "stays there";
      const receipt = method === "eth_getTransactionReceipt";
      const answer = receipt && !away ? null : other(method, params);
      if (receipt && answer !== null) {
        read += 1;
        away = then === "stays there";
      }
      return answer;
    });
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(read).toBeGreaterThan(0);
    expect(statusText()).toBe("Sent, waiting for confirmation");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("never asks the wallet to pay a quote that closed while the payer was connecting", async () => {
    const onExpire = vi.fn();
    const onWalletError = vi.fn();
    let connect: (accounts: string[]) => void = () => undefined;
    const { provider, methods } = browserWallet(HASH, 10n ** 30n, (method) =>
      method === "eth_requestAccounts" ? new Promise<string[]>((resolve) => { connect = resolve; }) : undefined);
    vi.stubGlobal("ethereum", provider);
    await renderCheckout({ onExpire, onWalletError });
    await user().click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
    await vi.waitFor(() => expect(methods).toContain("eth_requestAccounts"));
    await reach(0);
    expect(onExpire).not.toHaveBeenCalled();
    await act(async () => { connect([ADDRESS]); await vi.advanceTimersByTimeAsync(100); });
    expect(methods).not.toContain("eth_sendTransaction");
    expect(onWalletError).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ code: "failed", message: "The quote closed before the payment was requested. Nothing was sent." }),
      provider,
    );
    expect(statusText()).toBe("Quote expired. Do not send funds.");
    expect(onExpire).toHaveBeenCalledTimes(1);
  });

  describe("with a request open in the wallet", () => {
    let answer: { approve: (hash: string) => void; reject: (error: Error) => void };

    async function request(props: Partial<Parameters<typeof Checkout>[0]>) {
      const asked = vi.fn();
      const { provider } = browserWallet(HASH, 10n ** 30n, (method) =>
        method === "eth_sendTransaction"
          ? new Promise<string>((approve, reject) => { answer = { approve, reject }; asked(); })
          : node(null)(method, undefined));
      vi.stubGlobal("ethereum", provider);
      await renderCheckout(props);
      await user().click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
      await vi.waitFor(() => expect(asked).toHaveBeenCalled());
      await reach(0);
      expect(statusText()).toBe("Quote expired. A request is still open in your wallet.");
      expect(screen.getByText(/^Reject the request in your wallet, or finish it there\./)).toBeDefined();
      expect(screen.queryByRole("button", { name: "Start a new payment" })).toBeNull();
    }

    it("follows the payment when the wallet approves after the quote closed", async () => {
      const onExpire = vi.fn();
      const onChange = vi.fn<(state: CheckoutChange) => void>();
      await request({ onExpire, onChange });
      expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "expired", txHash: null, inFlight: true }));
      await act(async () => { answer.approve(HASH); await vi.advanceTimersByTimeAsync(100); });
      expect(statusText()).toBe(SENT);
      expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ txHash: HASH, inFlight: true }));
      expect(onExpire).not.toHaveBeenCalled();
    });

    it("expires as an unpaid quote once the wallet rejects", async () => {
      const onExpire = vi.fn();
      await request({ onExpire });
      expect(onExpire).not.toHaveBeenCalled();
      await act(async () => {
        answer.reject(Object.assign(new Error("rejected"), { code: 4001 }));
        await vi.advanceTimersByTimeAsync(100);
      });
      expect(statusText()).toMatch(/expired. Do not send funds/);
      expect(onExpire).toHaveBeenCalledTimes(1);
    });

    it("offers a new payment with a warning when the wallet never answers", async () => {
      const onExpire = vi.fn();
      await request({ onExpire });
      await reach(10 * 60);
      expect(statusText()).toBe("Quote expired. Your wallet has not answered.");
      expect(screen.getByText(/a new payment pays twice/)).toBeDefined();
      expect(onExpire).not.toHaveBeenCalled();
      await user().click(screen.getByRole("button", { name: "Start a new payment" }));
      expect(onExpire).toHaveBeenCalledTimes(1);
    });
  });

  it("does not claim a payment the payer only reported, nor ask for another right away", async () => {
    const onExpire = vi.fn();
    const onChange = vi.fn<(state: CheckoutChange) => void>();
    await renderCheckout({ onExpire, onChange });
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ inFlight: false, claimed: false }));
    await user().click(screen.getByRole("button", { name: "I've paid — check now" }));
    expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ status: "waiting", inFlight: true, claimed: true }));
    await reach(0);
    expect(statusText()).toBe("Quote expired. Your payment has not shown here yet.");
    expect(screen.getByText(/^If you paid, do not pay again:.* If you have not paid, do not send funds\.$/)).toBeDefined();
    expect(screen.queryByText(shownValue(ADDRESS))).toBeNull();
    expect(screen.queryByRole("button", { name: "Start a new payment" })).toBeNull();
    await reach(10 * 60);
    expect(statusText()).toBe("Quote expired. No payment has shown here.");
    expect(onExpire).not.toHaveBeenCalled();
    await user().click(screen.getByRole("button", { name: "Start a new payment" }));
    expect(onExpire).toHaveBeenCalledTimes(1);
  });
});

describe("Checkout's first payment method", () => {
  const announce = () =>
    act(() => {
      window.dispatchEvent(new CustomEvent("eip6963:announceProvider", {
        detail: { info: { uuid: "late", name: "Late wallet", icon: "", rdns: "wallet.test" }, provider: browserWallet(HASH).provider },
      }));
    });
  const selected = () => screen.getByRole("tab", { selected: true }).textContent;
  const touch = () => vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(hover: none) and (pointer: coarse)" }));

  it("is manual on a touch device, and its wallet once one announces itself late", async () => {
    touch();
    await renderCheckout();
    // Discovery has started.
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(selected()).toBe("Manual");
    announce();
    expect(selected()).toBe("Wallet");
  });

  it("stays where the payer is already using it when a wallet announces itself", async () => {
    touch();
    await renderCheckout();
    // Discovery has started.
    await act(() => vi.advanceTimersByTimeAsync(0));
    fireEvent.pointerDown(screen.getByRole("button", { name: "Copy Send to address" }));
    announce();
    expect(selected()).toBe("Manual");
  });

  it("shows the address and exact amount to copy under the QR code", async () => {
    await renderCheckout();
    expect(selected()).toBe("QR code");
    const panel = within(screen.getByRole("tabpanel"));
    expect(panel.getByText(shownValue(ADDRESS))).toBeDefined();
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    fireEvent.click(panel.getByRole("button", { name: "Copy Send to address" }));
    fireEvent.click(panel.getByRole("button", { name: "Copy Exact amount" }));
    expect(writeText.mock.calls).toEqual([[ADDRESS], ["100.502512562814070352"]]);
    await act(() => vi.advanceTimersByTimeAsync(0));
  });
});
