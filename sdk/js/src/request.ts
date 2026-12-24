/** The longest delay `setTimeout` takes; it fires at once on a longer one. */
const MAX_TIMEOUT_MS = 2 ** 31 - 1;

/**
 * Aborts `controller` with `signal`'s reason once `signal` aborts, at once if it already has.
 * Returns the function that stops following it. For `AbortSignal.any`, which Safari before 17.4 and
 * Chrome before 116 lack.
 */
export function followSignal(controller: AbortController, signal: AbortSignal | undefined): () => void {
  if (signal === undefined) {
    return () => undefined;
  }
  const abort = () => controller.abort(signal.reason);
  if (signal.aborted) {
    abort();
  } else {
    signal.addEventListener("abort", abort, { once: true });
  }
  return () => signal.removeEventListener("abort", abort);
}

/**
 * Runs `request` with a signal that aborts with the caller's, or at the deadline. Read the response
 * body inside `request`: the signal covers it until `request` settles, and then keeps no timer or listener.
 */
export async function withRequestSignal<T>(
  options: { signal?: AbortSignal; requestTimeout?: number },
  request: (signal: AbortSignal) => Promise<T>,
): Promise<T> {
  const controller = new AbortController();
  const unfollow = followSignal(controller, options.signal);
  const timer = setTimeout(
    () => controller.abort(new DOMException("The request timed out", "TimeoutError")),
    Math.min(options.requestTimeout ?? 10_000, MAX_TIMEOUT_MS),
  );
  try {
    return await request(controller.signal);
  } finally {
    clearTimeout(timer);
    unfollow();
  }
}

/** `apiBase` without trailing slashes, in linear time (a `/\/+$/` regex is quadratic). */
export function trimTrailingSlashes(apiBase: string): string {
  let end = apiBase.length;
  while (end > 0 && apiBase[end - 1] === "/") end -= 1;
  return apiBase.slice(0, end);
}
