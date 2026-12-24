/**
 * Runs `request` with a signal that aborts with the caller's, or after `timeoutMs`. Read the response
 * body inside `request`: the signal covers it until `request` settles, and then keeps no timer or
 * listener. As `@phala/pay` does (sdk/js/src/request.ts), for `AbortSignal.any`, which Safari before
 * 17.4 and Chrome before 116 lack.
 */
export async function withDeadline<T>(
  caller: AbortSignal | null | undefined,
  timeoutMs: number,
  request: (signal: AbortSignal) => Promise<T>,
): Promise<T> {
  const controller = new AbortController();
  const abort = () => controller.abort(caller?.reason);
  if (caller?.aborted === true) {
    abort();
  } else {
    caller?.addEventListener("abort", abort, { once: true });
  }
  const timer = setTimeout(
    () => controller.abort(new DOMException("The request timed out", "TimeoutError")),
    timeoutMs,
  );
  try {
    return await request(controller.signal);
  } finally {
    clearTimeout(timer);
    caller?.removeEventListener("abort", abort);
  }
}
