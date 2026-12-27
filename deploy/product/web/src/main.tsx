import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import { lazy, StrictMode } from "react";
import { hydrateRoot } from "react-dom/client";
import { mountChrome } from "./chrome.js";
import { DemoIsland } from "./DemoIsland.js";
import { ISLAND_PREFIXES } from "./islands.js";
import { CodeTabs } from "./home/CodeTabs.js";
import { DeployCommand } from "./home/Closing.js";
import { playScenes } from "./vignettes/play.js";
import "./index.css";

// A chunk loaded on demand can be missing while a deployment spreads, or once it has replaced the
// one this page came from: reload, as Vite documents (vite.dev/guide/build#load-error-handling).
// Once per tab, so that a chunk that stays missing shows its error instead of a reload loop.
window.addEventListener("vite:preloadError", () => {
  try {
    if (sessionStorage.getItem("chunk-reload") !== null) return;
    sessionStorage.setItem("chunk-reload", "1");
  } catch {
    return; // Without storage, nothing would stop a loop.
  }
  location.reload();
});

mountChrome();
playScenes();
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
    if (intent.signal.aborted) return;
    intent.abort();
    observer.disconnect();
    const Demo = lazy(() => import("./Demo.js"));
    hydrateRoot(demo, <StrictMode><DemoIsland demo={Demo} /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.demo });
  };
  const onHash = () => {
    if (location.hash === "#demo") activate();
  };
  observer.observe(demo);
  demo.addEventListener("focusin", activate, { signal: intent.signal });
  demo.addEventListener("pointerdown", activate, { signal: intent.signal });
  window.addEventListener("hashchange", onHash, { signal: intent.signal });
  onHash();
}
