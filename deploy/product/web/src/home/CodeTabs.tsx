import { useId, useRef, useState } from "react";
import { CopyButton } from "@/components/ui/copy-button";
import { CodeBody, CodeWindow, HighlightedLines } from "@/components/code";
import { cn } from "@/lib/utils";
import { CODE, CODE_NOTE } from "../content/code.js";
import { useHydrated } from "../islands.js";

/**
 * The integration's code, an island of its own: one window, a tab for each piece (the
 * WAI-ARIA tabs pattern: arrow keys move between tabs), the shown one's file name and copy button in
 * its header. Radix Tabs is not used here: it writes style attributes into the prerendered HTML,
 * which the CSP's style-src refuses. Without script the window shows every piece
 * under its name, and no tabs; the tabs and the copy button work once it hydrates.
 */
export function CodeTabs() {
  const hydrated = useHydrated();
  const id = useId();
  const [shown, setShown] = useState(0);
  const tabs = useRef<(HTMLButtonElement | null)[]>([]);
  const current = CODE[shown] ?? CODE[0];
  const select = (index: number) => {
    const next = (index + CODE.length) % CODE.length;
    setShown(next);
    tabs.current[next]?.focus();
  };
  return (
    <figure className="min-w-0">
      <CodeWindow
        footer={
          // The outcome the code leads to, as the webhook it waits for.
          <figcaption>
            {CODE_NOTE.before}<code className="font-mono text-mono text-foreground">{CODE_NOTE.code}</code>{CODE_NOTE.after}
          </figcaption>
        }
        header={
          <>
            <div role="tablist" aria-label="Integration code" className="flex h-full items-stretch gap-4 noscript:hidden sm:gap-6"
              onKeyDown={(event) => {
                if (event.key === "ArrowRight") select(shown + 1);
                else if (event.key === "ArrowLeft") select(shown - 1);
                else return;
                event.preventDefault();
              }}>
              {CODE.map(({ id: key, label }, index) => (
                <button key={key} ref={(node) => { tabs.current[index] = node; }} type="button" role="tab"
                  id={`${id}-tab-${key}`} aria-controls={`${id}-panel-${key}`} aria-selected={index === shown}
                  tabIndex={index === shown ? 0 : -1} disabled={!hydrated && index !== shown} onClick={() => setShown(index)}
                  className="relative text-sm font-medium text-muted-foreground transition-colors after:absolute after:inset-x-0 after:bottom-0 after:h-0.5 after:bg-foreground after:opacity-0 hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 aria-selected:text-foreground aria-selected:after:opacity-100">
                  {label}
                </button>
              ))}
            </div>
            <span className="hidden text-sm text-muted-foreground noscript:block">Integration code</span>
            <span data-markdown="omit" className="ml-auto font-mono text-mono text-muted-foreground max-sm:hidden noscript:hidden">{current?.file}</span>
            {hydrated && current !== undefined
              ? <CopyButton value={current.code} label={`Copy ${current.file}`} className="max-sm:ml-auto" />
              : <span aria-hidden="true" className="size-8 max-sm:ml-auto" />}
          </>
        }
      >
        {/* The panels share one grid cell, so the window is as tall as the longest snippet whichever
            is shown; the others are invisible (and so out of the accessibility tree too). */}
        <div className="grid">
          {CODE.map(({ id: key, label, file, lines }, index) => (
            <div key={key} role="tabpanel" id={`${id}-panel-${key}`} aria-labelledby={`${id}-tab-${key}`}
              className={cn("col-start-1 row-start-1 min-w-0", index !== shown && "invisible", "noscript:visible noscript:row-start-auto")}>
              <p className="hidden px-4 pt-4 text-sm font-medium text-muted-foreground noscript:block sm:px-5">{label}</p>
              {/* On a phone, 12px code in a 16px margin: the snippets' 45-character lines fit 390px. */}
              <CodeBody label={file} className="text-xs/relaxed sm:text-mono">
                <HighlightedLines lines={lines} />
              </CodeBody>
            </div>
          ))}
        </div>
      </CodeWindow>
    </figure>
  );
}
