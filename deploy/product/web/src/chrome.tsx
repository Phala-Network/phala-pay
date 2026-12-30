import { StrictMode } from "react";
import { hydrateRoot } from "react-dom/client";
import { isSection } from "./SiteHeader.js";
import { SiteFooter } from "./SiteFooter.js";
import { Header } from "./Header.js";
import { ISLAND_PREFIXES } from "./islands.js";
import { OnboardAgent } from "./OnboardAgent.js";

/** Mount the interactions pages share: the header, the footer, and any "Onboard your agent" button. */
export function mountChrome() {
  const header = document.getElementById("site-header");
  const footer = document.getElementById("site-footer");
  if (header !== null) {
    const current = header.dataset["current"];
    hydrateRoot(header, <StrictMode><Header current={isSection(current) ? current : null} /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.header });
  }
  for (const button of document.querySelectorAll('[id^="onboard-"]')) {
    hydrateRoot(button, <StrictMode><OnboardAgent /></StrictMode>, { identifierPrefix: `${button.id}-` });
  }
  if (footer !== null) hydrateRoot(footer, <StrictMode><SiteFooter /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.footer });
}
