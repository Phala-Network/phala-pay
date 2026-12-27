/**
 * Loads a chunk the demo cannot start without. It can be missing while a deployment spreads, or once
 * one has replaced the page's own: then the page reloads, as Vite documents
 * (vite.dev/guide/build#load-error-handling), but once per tab, so a chunk that stays missing shows
 * its error instead of a reload loop. Only for chunks loaded before a visitor can pay: a reload
 * loses the payment or deposit address on the page.
 */
export function reloadOnce<T>(chunk: Promise<T>): Promise<T> {
  return chunk.catch((error: unknown) => {
    if (firstFailure()) location.reload();
    throw error;
  });
}

function firstFailure(): boolean {
  try {
    if (sessionStorage.getItem("chunk-reload") !== null) return false;
    sessionStorage.setItem("chunk-reload", "1");
    return true;
  } catch {
    return false; // Without storage, nothing would stop a loop.
  }
}
