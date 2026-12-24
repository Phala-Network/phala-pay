import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createCheckout, retrieveDepositAddress, retrieveQuote } from "../src/index.js";
import { ADDRESS, API_BASE, CLIENT_SECRET, quote } from "./fixtures.js";

/** A stalled request that obeys the fetch cancellation contract. */
function stalled(signal: AbortSignal | null | undefined): Promise<Response> {
  if (signal == null) throw new Error("missing request signal");
  return new Promise((_, reject) => {
    const abort = () => reject(signal.reason as Error);
    signal.addEventListener("abort", abort, { once: true });
    if (signal.aborted) abort();
  });
}

const options = { clientSecret: CLIENT_SECRET, expectedAddress: ADDRESS, apiBase: API_BASE };
const addressOptions = {
  clientSecret: `da_${"0d".repeat(16)}_secret_${"ab".repeat(24)}`,
  apiBase: API_BASE,
};

describe("request cancellation", () => {
  it("applies deadlines to both public reads", async () => {
    const fetch: typeof globalThis.fetch = (_, init) => stalled(init?.signal);
    await expect(retrieveQuote({ ...options, fetch, requestTimeout: 10 })).rejects.toMatchObject({
      name: "TimeoutError",
    });
    await expect(
      retrieveDepositAddress({ ...addressOptions, fetch, requestTimeout: 10 }),
    ).rejects.toMatchObject({ name: "TimeoutError" });
  });

  it("composes caller cancellation with the deadline", async () => {
    const controller = new AbortController();
    const fetch: typeof globalThis.fetch = (_, init) => stalled(init?.signal);
    const quoteRead = retrieveQuote({ ...options, fetch, signal: controller.signal });
    const addressRead = retrieveDepositAddress({
      ...addressOptions,
      fetch,
      signal: controller.signal,
    });
    controller.abort();
    await expect(quoteRead).rejects.toMatchObject({ name: "AbortError" });
    await expect(addressRead).rejects.toMatchObject({ name: "AbortError" });
  });

  it("keeps the deadline active while reading the response body", async () => {
    const fetch: typeof globalThis.fetch = (_, init) =>
      Promise.resolve(
        new Response(
          new ReadableStream({
            start(controller) {
              init?.signal?.addEventListener("abort", () => controller.error(init.signal?.reason), {
                once: true,
              });
            },
          }),
        ),
      );
    await expect(retrieveQuote({ ...options, fetch, requestTimeout: 10 })).rejects.toMatchObject({
      code: "invalid_response",
      cause: { name: "TimeoutError" },
    });
  });

  it("retries after a hung request times out instead of keeping refresh blocked", async () => {
    let calls = 0;
    const fetch: typeof globalThis.fetch = (_, init) => {
      calls += 1;
      return calls === 1 ? stalled(init?.signal) : Promise.resolve(Response.json(quote()));
    };
    const session = createCheckout({
      ...options,
      fetch,
      requestTimeout: 10,
      pollInterval: 5,
      now: () => (quote().expires_at - 10) * 1000,
    });
    try {
      await session.refresh();
      expect(session.getState()).toMatchObject({ error: null, reconnecting: true });
      await new Promise((resolve) => setTimeout(resolve, 30));
      expect(calls).toBeGreaterThan(1);
      expect(session.getState().status).toBe("waiting");
      expect(session.getState().error).toBeNull();
    } finally {
      session.destroy();
    }
  });

  it("destroy aborts in-flight reads and prevents further refreshes and notifications", async () => {
    let signal: AbortSignal | null | undefined;
    let calls = 0;
    const fetch: typeof globalThis.fetch = (_, init) => {
      calls += 1;
      signal = init?.signal;
      return stalled(signal);
    };
    const session = createCheckout({ ...options, fetch });
    let notifications = 0;
    session.subscribe(() => {
      notifications += 1;
    });
    const active = session.refresh();
    session.destroy();
    expect(signal?.aborted).toBe(true);
    await active;
    await session.refresh();
    expect(calls).toBe(1);
    expect(notifications).toBe(0);
  });
});

// Safari before 17.4 and Chrome before 116 have no `AbortSignal.any`.
describe("without AbortSignal.any", () => {
  beforeEach(() => {
    vi.stubGlobal("AbortSignal", {});
    vi.useFakeTimers({ now: (quote().expires_at - 600) * 1000 });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("follows a checkout to its credit, leaving no timer or listener behind", async () => {
    const caller = new AbortController();
    const add = vi.spyOn(caller.signal, "addEventListener");
    const remove = vi.spyOn(caller.signal, "removeEventListener");
    const answers = [quote(), quote({ payment_status: "seen" }), quote({ status: "complete", payment_status: "credited" })];
    const signals: (AbortSignal | null | undefined)[] = [];
    const fetch: typeof globalThis.fetch = (_, init) => {
      signals.push(init?.signal);
      return Promise.resolve(Response.json(answers[signals.length - 1]));
    };
    const session = createCheckout({ ...options, fetch, pollInterval: 1000, signal: caller.signal });
    await vi.advanceTimersByTimeAsync(0);
    expect(session.getState()).toMatchObject({ status: "waiting", error: null });
    // Between two reads only the next poll is scheduled, not the last read's deadline.
    expect(vi.getTimerCount()).toBe(1);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(session.getState().status).toBe("credited");
    expect(signals).toHaveLength(3);
    expect(vi.getTimerCount()).toBe(0);
    session.destroy();
    // However many reads it made, the checkout listens to the caller's signal once.
    expect(add).toHaveBeenCalledTimes(1);
    expect(remove).toHaveBeenCalledWith("abort", add.mock.calls[0]?.[1]);
  });

  it("aborts a read with the caller's reason, at once for an aborted signal", async () => {
    const reason = new Error("left the page");
    const fetch: typeof globalThis.fetch = (_, init) => stalled(init?.signal);
    const caller = new AbortController();
    const remove = vi.spyOn(caller.signal, "removeEventListener");
    const read = retrieveQuote({ ...options, fetch, signal: caller.signal });
    caller.abort(reason);
    await expect(read).rejects.toBe(reason);
    expect(remove).toHaveBeenCalledTimes(1);
    await expect(retrieveQuote({ ...options, fetch, signal: caller.signal })).rejects.toBe(reason);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("starts nothing for a checkout whose signal is already aborted", async () => {
    const fetch = vi.fn<typeof globalThis.fetch>();
    const caller = new AbortController();
    caller.abort();
    createCheckout({ ...options, fetch, signal: caller.signal });
    document.dispatchEvent(new Event("visibilitychange"));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetch).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });
});
