import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import { lazy, StrictMode } from "react";
import { hydrateRoot } from "react-dom/client";
import { mountChrome } from "./chrome.js";
import { DemoIsland } from "./DemoIsland.js";
import { ISLAND_PREFIXES } from "./islands.js";
import { CodeTabs } from "./home/CodeTabs.js";
import { DeployCommand } from "./home/Closing.js";
import { reloadOnce } from "./reload-once.js";
import { playScenes } from "./vignettes/play.js";
import "./index.css";

mountChrome();
if (document.prerendering) document.addEventListener("prerenderingchange", playScenes, { once: true });
else playScenes();
// Warm ordinary browsers that do not implement Speculation Rules. This runs only after the page
// is interactive and never in a prerendered document, so speculative pages stay inert.
if (!document.prerendering) {
  const prefetch = () => {
    const seen = new Set<string>();
    for (const anchor of document.querySelectorAll<HTMLAnchorElement>("a[href]")) {
      const url = new URL(anchor.href, location.href);
      if (url.origin !== location.origin || url.hash !== "" || url.pathname === location.pathname || seen.has(url.href)) continue;
      seen.add(url.href);
      const link = document.createElement("link");
      link.rel = "prefetch";
      link.href = url.href;
      document.head.append(link);
    }
  };
  if ("requestIdleCallback" in window) window.requestIdleCallback(prefetch, { timeout: 2000 });
  else window.setTimeout(prefetch, 1000);
}
const codeTabs = document.getElementById("code-tabs");
if (codeTabs !== null) hydrateRoot(codeTabs, <StrictMode><CodeTabs /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.code });
const deployCommand = document.getElementById("deploy-command");
if (deployCommand !== null) hydrateRoot(deployCommand, <StrictMode><DeployCommand /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.deployCommand });
// Keep the server-rendered panels until a visitor approaches them. After activation
// the checkout stays mounted even if the visitor scrolls away during settlement.
const demo = document.getElementById("demo-root");
if (demo !== null) {
  const observer = new IntersectionObserver((entries) => {
    if (entries.some((entry) => entry.isIntersecting)) activate();
  }, { rootMargin: "300px" });
  const intent = new AbortController();
  const activate = () => {
    if (intent.signal.aborted || document.prerendering) return;
    intent.abort();
    observer.disconnect();
    const Demo = lazy(() => reloadOnce(import("./Demo.js")));
    hydrateRoot(demo, <StrictMode><DemoIsland demo={Demo} /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.demo });
  };
  const onHash = () => {
    if (location.hash === "#demo") activate();
  };
  observer.observe(demo);
  demo.addEventListener("focusin", activate, { signal: intent.signal });
  demo.addEventListener("pointerdown", activate, { signal: intent.signal });
  window.addEventListener("hashchange", onHash, { signal: intent.signal });
  document.addEventListener("prerenderingchange", activate, { signal: intent.signal });
  onHash();
}
