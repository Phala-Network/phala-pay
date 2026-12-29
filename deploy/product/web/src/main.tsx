import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "@fontsource/marcellus/latin.css";
import { lazy, StrictMode } from "react";
import { hydrateRoot } from "react-dom/client";
import { mountChrome } from "./chrome.js";
import { DemoIsland } from "./DemoIsland.js";
import { ISLAND_PREFIXES } from "./islands.js";
import { CodeTabs } from "./home/CodeTabs.js";
import { DeployCommand } from "./home/Closing.js";
import { reloadOnce } from "./reload-once.js";
import { playScenes } from "./vignettes/play.js";
import { isPrerendering } from "./prerendering.js";
import "./index.css";

mountChrome();
if (isPrerendering()) document.addEventListener("prerenderingchange", playScenes, { once: true });
else playScenes();
const codeTabs = document.getElementById("code-tabs");
if (codeTabs !== null) hydrateRoot(codeTabs, <StrictMode><CodeTabs /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.code });
const deployCommand = document.getElementById("deploy-command");
if (deployCommand !== null) hydrateRoot(deployCommand, <StrictMode><DeployCommand /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.deployCommand });
// Keep the server-rendered panels until a visitor approaches them. After activation
// the checkout stays mounted even if the visitor scrolls away during settlement.
const demo = document.getElementById("demo-root");
if (demo !== null) {
  let nearDemo = false;
  let hashRequested = location.hash === "#demo";
  const observer = new IntersectionObserver((entries) => {
    if (entries.some((entry) => entry.isIntersecting)) {
      nearDemo = true;
      activate();
    }
  }, { rootMargin: "300px" });
  const intent = new AbortController();
  const activate = () => {
    if (intent.signal.aborted || isPrerendering()) return;
    intent.abort();
    observer.disconnect();
    const Demo = lazy(() => reloadOnce(import("./Demo.js")));
    hydrateRoot(demo, <StrictMode><DemoIsland demo={Demo} /></StrictMode>, { identifierPrefix: ISLAND_PREFIXES.demo });
  };
  const onHash = () => {
    hashRequested = location.hash === "#demo";
    if (hashRequested) activate();
  };
  observer.observe(demo);
  demo.addEventListener("focusin", activate, { signal: intent.signal });
  demo.addEventListener("pointerdown", activate, { signal: intent.signal });
  window.addEventListener("hashchange", onHash, { signal: intent.signal });
  document.addEventListener("prerenderingchange", () => {
    if (nearDemo || hashRequested) activate();
  }, { signal: intent.signal });
  onHash();
}
