import { StrictMode } from "react";
import { hydrateRoot } from "react-dom/client";
import { isSection } from "./SiteHeader.js";
import { SiteFooter } from "./SiteFooter.js";
import { Header } from "./Header.js";
import { ISLAND_PREFIXES } from "./islands.js";
import { isPrerendering } from "./prerendering.js";

/** Mount shared interactions without replacing the static page body. */
export function mountChrome() {
  const supports = Reflect.get(HTMLScriptElement, "supports");
  const supportsSpeculation = typeof supports === "function" && Boolean(supports.call(HTMLScriptElement, "speculationrules"));
  if (!isPrerendering() && !supportsSpeculation) {
    const prefetch = (event: Event) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      const anchor = target.closest<HTMLAnchorElement>("a[href]");
      if (anchor === null || anchor.dataset.prefetched !== undefined) return;
      const url = new URL(anchor.href, location.href);
      if (url.origin !== location.origin || url.pathname === location.pathname || url.hash !== "" || url.pathname === "/deploy.sh" || /^\/deploy\/[^/]+\.sh$/.test(url.pathname) || url.pathname.startsWith("/3ous/") || url.pathname.startsWith("/cdn-cgi/")) return;
      anchor.dataset.prefetched = "";
      const link = document.createElement("link");
      link.rel = "prefetch";
      link.href = url.href;
      document.head.append(link);
    };
    for (const type of ["pointerover", "focusin", "touchstart"]) document.addEventListener(type, prefetch, { passive: true });
  }
  const header = document.getElementById("site-header");
  const footer = document.getElementById("site-footer");
  if (header !== null) {
    const current = header.dataset["current"];
    hydrateRoot(header, <StrictMode><Header current={isSection(current) ? current : null} /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.header });
  }
  if (footer !== null) hydrateRoot(footer, <StrictMode><SiteFooter /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.footer });
}
