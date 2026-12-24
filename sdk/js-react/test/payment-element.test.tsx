import axe from "axe-core";
import { Profiler, StrictMode, useState } from "react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { PaymentElement, type PaymentElementState } from "../src/index.js";
import { ADDRESS, API_BASE, CLIENT_SECRET, browserWallet, choose, chosen, quote } from "./fixtures.js";

const OPTIONS = [
  { chain_id: 11155111, asset: "pha", price: "Market rate" },
  { chain_id: 84532, asset: "usdc", price: "$1.00" },
];
const PARAMS = { clientSecret: CLIENT_SECRET, expectedAddress: ADDRESS, apiBase: API_BASE };
type CreateQuote = (option: (typeof OPTIONS)[number], request: { idempotencyKey: string }) => Promise<typeof PARAMS>;

let served: ReturnType<typeof quote>;

beforeEach(() => {
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  served = quote({ expires_at: Math.floor(Date.now() / 1000) + 900 });
  vi.stubGlobal("fetch", () => Promise.resolve(Response.json(served)));
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("creates the quote once, on submit, with the chosen option, then shows its checkout", async () => {
  const createQuote = vi.fn<CreateQuote>(() => Promise.resolve(PARAMS));
  const onChange = vi.fn<(state: PaymentElementState) => void>();
  const { container } = render(
    <StrictMode>
      <PaymentElement options={OPTIONS} amount={1000} createQuote={createQuote} onChange={onChange} renderDetail={(option) => option.price} />
    </StrictMode>,
  );
  expect(createQuote).not.toHaveBeenCalled();
  expect((await axe.run(container, { rules: { "color-contrast": { enabled: false } } })).violations).toEqual([]);
  choose("Token", "USDC");
  const pay = screen.getByRole("button", { name: "Pay $10.00 in USDC" });
  fireEvent.click(pay);
  fireEvent.click(pay);
  fireEvent.submit(pay.closest("form") ?? pay);
  expect(createQuote).toHaveBeenCalledTimes(1);
  expect(createQuote.mock.calls[0]?.[0]).toBe(OPTIONS[1]);
  expect(screen.getByRole("button", { name: "Starting your payment…" })).toHaveProperty("disabled", true);

  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
  await waitFor(() => expect(onChange.mock.lastCall?.[0].checkout?.status).toBe("waiting"));
  fireEvent.click(screen.getByRole("button", { name: "Back" }));
  expect(chosen()).toBe("USDC · Base Sepolia");
  expect(onChange).toHaveBeenLastCalledWith({ step: "options", checkout: null });
});

it("has no way back from a sent payment until it is final, and reports its hash", async () => {
  const hash = `0x${"ab".repeat(32)}`;
  vi.stubGlobal("ethereum", browserWallet(hash).provider);
  const onChange = vi.fn<(state: PaymentElementState) => void>();
  // Every commit's DOM: "Back" or a wallet button never shows beside "Sent", not even for one render.
  const beside: string[] = [];
  render(
    <Profiler
      id="element"
      onRender={() => {
        if (document.body.textContent.includes("Sent, waiting for confirmation")) {
          beside.push(...[...document.querySelectorAll("button")].map((b) => b.textContent).filter((t) => /^(Back|Pay with)/.test(t)));
        }
      }}
    >
      <PaymentElement options={OPTIONS} createQuote={() => Promise.resolve(PARAMS)} onChange={onChange} pollInterval={20} />
    </Profiler>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  fireEvent.click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
  expect(await screen.findByText("Sent, waiting for confirmation")).toBeDefined();
  expect(beside).toEqual([]);

  await waitFor(() => expect(onChange.mock.lastCall?.[0].checkout).toMatchObject({ status: "waiting", txHash: hash }));
  expect(screen.getByRole("status").textContent).toBe("Sent, waiting for confirmation");
  expect(screen.queryByRole("button", { name: "Back" })).toBeNull();
  expect(screen.queryByRole("button", { name: /^Pay with/ })).toBeNull();

  served = { ...served, payment_status: "credited", amount_credited: 2500 };
  expect(await screen.findByRole("button", { name: "Start a new payment" })).toBeDefined();
});

it("reports a credit before the browser can paint it, so a host's own view replaces the checkout at once", async () => {
  function Host() {
    const [credited, setCredited] = useState(false);
    return credited ? (
      <p>Receipt</p>
    ) : (
      <PaymentElement
        options={OPTIONS}
        createQuote={() => Promise.resolve(PARAMS)}
        onChange={({ checkout }) => setCredited(checkout?.status === "credited")}
        pollInterval={20}
      />
    );
  }
  render(<Host />);
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
  // What each task leaves in the DOM, as the browser may paint it: an observer runs once a task's
  // synchronous renders are done.
  const left: string[] = [];
  const observer = new MutationObserver(() => left.push(document.body.textContent));
  observer.observe(document.body, { childList: true, characterData: true, subtree: true });
  served = { ...served, payment_status: "credited", amount_credited: 2500 };
  expect(await screen.findByText("Receipt")).toBeDefined();
  observer.disconnect();
  expect(left).toEqual(["Receipt"]);
});

it("shows a failed quote and lets the payer try again", async () => {
  const error = new Error("backend down");
  const createQuote = vi.fn().mockRejectedValueOnce(error).mockResolvedValueOnce(PARAMS);
  const onError = vi.fn();
  render(<PaymentElement options={OPTIONS} createQuote={createQuote} onError={onError} />);
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  expect((await screen.findByRole("alert")).textContent).toBe("Could not start the payment. Try again.");
  expect(onError).toHaveBeenCalledWith(error);
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
  expect(createQuote).toHaveBeenCalledTimes(2);
  expect(screen.queryByRole("alert")).toBeNull();
});

it("shows the host's message for a failure, else its own", async () => {
  const createQuote = vi
    .fn<CreateQuote>()
    .mockRejectedValueOnce(new Error("amount_too_small"))
    .mockRejectedValueOnce(new Error("timeout"))
    .mockResolvedValue(PARAMS);
  const errorMessage = (cause: unknown) =>
    cause instanceof Error && cause.message === "amount_too_small" ? "The minimum top-up is $5.00." : null;
  render(
    <PaymentElement options={OPTIONS} createQuote={createQuote} errorMessage={errorMessage} />,
  );
  const pay = screen.getByRole("button", { name: "Pay in PHA" });
  fireEvent.click(pay);
  expect((await screen.findByRole("alert")).textContent).toBe("The minimum top-up is $5.00.");
  fireEvent.click(pay);
  await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("Could not start the payment. Try again."));
  // Only one alert at a time, and the retry is the same request.
  expect(screen.getAllByRole("alert")).toHaveLength(1);
  expect(createQuote.mock.calls[1]?.[1].idempotencyKey).toBe(createQuote.mock.calls[0]?.[1].idempotencyKey);
});

it("places the host's summary and button in the form, only while choosing", async () => {
  const createQuote = vi.fn<CreateQuote>(() => Promise.resolve(PARAMS));
  render(
    <PaymentElement hideSubmit options={OPTIONS} createQuote={createQuote}>
      <p>Total $10.00</p>
      <button type="submit">Top up</button>
    </PaymentElement>,
  );
  expect(screen.getAllByRole("button").map((button) => button.textContent)).toEqual(["Top up"]);
  fireEvent.click(screen.getByRole("button", { name: "Top up" }));
  expect(createQuote.mock.calls[0]?.[0]).toBe(OPTIONS[0]);
  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
  expect(screen.queryByText("Total $10.00")).toBeNull();
});

it("is submitted by the host's own button when its submit is hidden", async () => {
  const createQuote = vi.fn<CreateQuote>(() => Promise.resolve(PARAMS));
  render(
    <>
      <PaymentElement id="pay" hideSubmit options={OPTIONS} createQuote={createQuote} />
      <button type="submit" form="pay">
        Top up
      </button>
    </>,
  );
  expect(screen.getAllByRole("button").map((button) => button.textContent)).toEqual(["Top up"]);
  fireEvent.click(screen.getByRole("button", { name: "Top up" }));
  expect(createQuote.mock.calls[0]?.[0]).toBe(OPTIONS[0]);
  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
});

it("creates each quote with its own idempotency key, kept only to retry a failure", async () => {
  const createQuote = vi
    .fn<CreateQuote>()
    .mockRejectedValueOnce(new Error("timeout"))
    .mockRejectedValueOnce(new Error("timeout"))
    .mockResolvedValue(PARAMS);
  render(<PaymentElement options={OPTIONS} createQuote={createQuote} />);
  const key = (call: number) => createQuote.mock.calls[call]?.[1].idempotencyKey;

  // A retry of the same option after a failure is the same request.
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  await screen.findByRole("alert");
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  await screen.findByRole("alert");
  expect(key(1)).toBe(key(0));

  // Another option is another quote.
  choose("Token", "USDC");
  fireEvent.click(screen.getByRole("button", { name: "Pay in USDC" }));
  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
  expect(key(2)).not.toBe(key(1));

  // Back from a created quote, the same option asks for a new one.
  fireEvent.click(screen.getByRole("button", { name: "Back" }));
  fireEvent.click(screen.getByRole("button", { name: "Pay in USDC" }));
  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
  expect(key(3)).not.toBe(key(2));
  expect(new Set([key(0), key(2), key(3)]).size).toBe(3);
  expect(key(0)).toMatch(/^[0-9a-f-]{36}$/);
});

it("asks with a new idempotency key once the amount changed after a failure", async () => {
  const createQuote = vi.fn<CreateQuote>().mockRejectedValueOnce(new Error("amount_too_small")).mockResolvedValue(PARAMS);
  const { rerender } = render(<PaymentElement options={OPTIONS} amount={300} createQuote={createQuote} />);
  fireEvent.click(screen.getByRole("button", { name: "Pay $3.00 in PHA" }));
  await screen.findByRole("alert");
  rerender(<PaymentElement options={OPTIONS} amount={2000} createQuote={createQuote} />);
  fireEvent.click(screen.getByRole("button", { name: "Pay $20.00 in PHA" }));
  expect(await screen.findByText("Waiting for your payment")).toBeDefined();
  const [first, second] = createQuote.mock.calls.map((call) => call[1].idempotencyKey);
  expect(second).not.toBe(first);
});

it("offers a new payment only ten minutes after the quote expired on a payment the payer reported", async () => {
  const onExpire = vi.fn();
  render(<PaymentElement options={OPTIONS} createQuote={() => Promise.resolve(PARAMS)} onExpire={onExpire} pollInterval={20} />);
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  fireEvent.click(await screen.findByRole("button", { name: "I've paid — check now" }));
  // Reported, so there is no way back even before the quote closes.
  await waitFor(() => expect(screen.queryByRole("button", { name: "Back" })).toBeNull());
  const closedFor = (seconds: number) => {
    served = { ...served, expires_at: Math.floor(Date.now() / 1000) - seconds };
  };
  closedFor(1);
  expect(await screen.findByText("Quote expired. Your payment has not shown here yet.")).toBeDefined();
  await waitFor(() => expect(screen.queryByRole("button", { name: /^(Back|Start a new payment)$/ })).toBeNull());
  expect(onExpire).not.toHaveBeenCalled();
  closedFor(600);
  // The element's own way to a new payment, once, beside the warning.
  expect(await screen.findAllByRole("button", { name: "Start a new payment" })).toHaveLength(1);
  expect(screen.getByText(/a new payment pays twice/)).toBeDefined();
  await waitFor(() => expect(onExpire).toHaveBeenCalledTimes(1));
});

it("offers a new payment on an unpaid expired quote at once, with a caution", async () => {
  const onExpire = vi.fn();
  render(<PaymentElement options={OPTIONS} createQuote={() => Promise.resolve(PARAMS)} onExpire={onExpire} pollInterval={20} />);
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  await screen.findByText("Waiting for your payment");
  served = { ...served, expires_at: Math.floor(Date.now() / 1000) - 1 };
  expect(await screen.findByRole("button", { name: "Start a new payment" })).toBeDefined();
  expect(screen.getByText(/^If you already paid, do not pay again/)).toBeDefined();
  expect(onExpire).toHaveBeenCalledTimes(1);
});

it.each(["after going back", "after unmounting"])("hands the host a hash the wallet returns %s, for the quote it pays", async (left) => {
  const hash = `0x${"ab".repeat(32)}`;
  let approve: (hash: string) => void = () => undefined;
  const { provider } = browserWallet(hash, 10n ** 30n, (method) =>
    method === "eth_sendTransaction" ? new Promise<string>((resolve) => { approve = resolve; }) : undefined);
  const request = vi.spyOn(provider, "request");
  vi.stubGlobal("ethereum", provider);
  const onSent = vi.fn();
  const view = render(<PaymentElement options={OPTIONS} createQuote={() => Promise.resolve(PARAMS)} onSent={onSent} pollInterval={20} />);
  fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
  fireEvent.click(await screen.findByRole("button", { name: "Pay with Browser wallet" }));
  await waitFor(() => expect(request.mock.calls.map(([call]) => call.method)).toContain("eth_sendTransaction"));
  if (left === "after unmounting") {
    view.unmount();
  } else {
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    // Another quote, whose checkout the late hash must not touch.
    const other = "qt_1111";
    served = quote({ id: other, expires_at: served.expires_at });
    view.rerender(<PaymentElement options={OPTIONS} createQuote={() => Promise.resolve({ ...PARAMS, clientSecret: `${other}_secret_ab` })} onSent={onSent} pollInterval={20} />);
    fireEvent.click(screen.getByRole("button", { name: "Pay in PHA" }));
    await screen.findByText("Waiting for your payment");
  }
  approve(hash);
  await waitFor(() => expect(onSent).toHaveBeenCalledExactlyOnceWith(hash, expect.objectContaining({ id: quote().id })));
  if (left === "after going back") {
    expect(screen.getByRole("button", { name: "Back" })).toBeDefined();
    expect(screen.queryByText("Sent, waiting for confirmation")).toBeNull();
  }
});
