import assert from "node:assert/strict";
import test from "node:test";
import { withDeadline } from "../src/lib/deadline.ts";

/** A request that never answers: it settles only when its signal aborts, as `fetch` does. */
function stalled(signal: AbortSignal): Promise<never> {
  return new Promise((_, reject) => {
    const abort = () => reject(signal.reason as Error);
    if (signal.aborted) abort();
    signal.addEventListener("abort", abort, { once: true });
  });
}

// Safari before 17.4 and Chrome before 116 have no `AbortSignal.any`.
await test("without AbortSignal.any, a request ends with its caller's abort or at its deadline", async (t) => {
  const any = Object.getOwnPropertyDescriptor(AbortSignal, "any");
  assert.ok(any);
  Reflect.deleteProperty(AbortSignal, "any");
  t.after(() => Object.defineProperty(AbortSignal, "any", any));

  const caller = new AbortController();
  const reason = new Error("left the page");
  const pending = withDeadline(caller.signal, 60_000, stalled);
  caller.abort(reason);
  await assert.rejects(pending, reason);
  await assert.rejects(withDeadline(caller.signal, 60_000, stalled), reason);

  await assert.rejects(withDeadline(new AbortController().signal, 1, stalled), { name: "TimeoutError" });
  assert.equal(await withDeadline(undefined, 60_000, () => Promise.resolve("answer")), "answer");
});
