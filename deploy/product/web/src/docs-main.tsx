import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "@fontsource/marcellus/latin.css";
import { mountChrome } from "./chrome.js";
import { mountScrollSpy } from "./scroll-spy.js";
import "./index.css";

// The docs and the API reference stay prerendered. On the client the shared chrome is mounted, and
// each code block's copy button, hidden in the static HTML where it could not work, is wired up;
// the sidebar and the outline mark the section in view.
mountChrome();
mountScrollSpy();
for (const button of document.querySelectorAll<HTMLButtonElement>("button[data-copy]")) {
  const code = button.closest(".code-block")?.querySelector("pre");
  if (code == null) continue;
  button.hidden = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  button.addEventListener("click", () => {
    navigator.clipboard.writeText(code.textContent).then(
      () => { button.textContent = "Copied"; },
      () => { button.textContent = "Could not copy"; },
    ).finally(() => {
      clearTimeout(timer);
      timer = setTimeout(() => { button.textContent = "Copy"; }, 1500);
    });
  });
}

// A link to a section folded in a closed <details> (the changelog's earlier versions) opens it, on
// arrival and as the hash changes, where the browser does not already.
const reveal = () => {
  const target = location.hash === "" ? null : document.getElementById(decodeURIComponent(location.hash.slice(1)));
  const folded = target?.parentElement?.closest("details");
  if (target == null || folded == null || folded.open) return;
  folded.open = true;
  target.scrollIntoView();
};
reveal();
addEventListener("hashchange", reveal);
