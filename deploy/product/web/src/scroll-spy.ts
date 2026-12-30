/**
 * Marks where the reader is in a long page, as Stripe's API reference and most docs sites do: in
 * each shown list marked `data-scroll-spy`, the link to the last section whose top has passed under
 * the header carries `aria-current="location"` (the one link per list; none above the first
 * section). Hidden lists (a narrower layout's copy) are left unmarked, so the page has one marked
 * link per visible list. Without script the lists are plain links, and deep links work as before.
 */
export function mountScrollSpy() {
  const lists = [...document.querySelectorAll<HTMLElement>("[data-scroll-spy]")];
  if (lists.length === 0) return;
  const links = lists.map((list) => [...list.querySelectorAll<HTMLAnchorElement>('a[href^="#"]')]);
  const ids = [...new Set(links.flat().map((link) => decodeURIComponent(link.hash.slice(1))))];
  const targets = ids.map((id) => document.getElementById(id)).filter((target) => target !== null)
    .sort((left, right) => (left.compareDocumentPosition(right) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1));
  const header = document.getElementById("site-header");
  let frame = 0;

  const update = () => {
    frame = 0;
    // A section is current once its top is within a line of the header's foot (its scroll margin).
    const line = (header?.getBoundingClientRect().bottom ?? 0) + 32;
    let current: string | null = null;
    for (const target of targets) {
      if (target.getBoundingClientRect().top > line) break;
      current = target.id;
    }
    // At the page's foot, the last section is current even when it is too short to reach the line.
    if (window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 2) current = targets.at(-1)?.id ?? current;
    lists.forEach((list, index) => {
      const shown = list.getClientRects().length > 0;
      for (const link of links[index] ?? []) {
        const on = shown && decodeURIComponent(link.hash.slice(1)) === current;
        if (on === (link.getAttribute("aria-current") === "location")) continue;
        if (on) {
          link.setAttribute("aria-current", "location");
          keepInView(link);
        } else link.removeAttribute("aria-current");
      }
    });
  };
  const schedule = () => {
    if (frame === 0) frame = requestAnimationFrame(update);
  };
  addEventListener("scroll", schedule, { passive: true });
  addEventListener("resize", schedule, { passive: true });
  addEventListener("hashchange", schedule);
  // A list shown later (the phone's navigation, a native <details>, opened) is marked as it opens.
  document.addEventListener("toggle", schedule, { capture: true });
  // With the page's first frame, not before: measuring now would hold DOMContentLoaded for the layout.
  schedule();
}

/** The marked link scrolled into its list's own scrolling box, without moving the page. */
function keepInView(link: HTMLElement) {
  let box = link.parentElement;
  while (box !== null && !(box.scrollHeight > box.clientHeight && /auto|scroll/.test(getComputedStyle(box).overflowY))) box = box.parentElement;
  if (box === null) return;
  const { top, bottom } = link.getBoundingClientRect();
  const frame = box.getBoundingClientRect();
  if (top < frame.top) box.scrollTop -= frame.top - top + 16;
  else if (bottom > frame.bottom) box.scrollTop += bottom - frame.bottom + 16;
}
