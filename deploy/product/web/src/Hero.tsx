import { useId, useRef, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { CopyButton } from "@/components/ui/copy-button";
import { CodeBody, CodeWindow, HighlightedLines } from "@/components/code";
import { cn } from "@/lib/utils";
import { GRID, LEFT, RIGHT } from "./layout.js";
import { useHydrated } from "./islands.js";
import { HERO_CODE, HERO_CODE_NOTE } from "./content/hero-code.js";
import { HERO_FACTS, HERO_SUBHEAD, TAGLINE } from "./content/site.js";
import { unbroken } from "./text.js";
import { LINKS, CONTAINER, DeployButton, ReleaseBadge } from "./siteParts.js";

// The headline, the way to run it (self-hosting on Phala Cloud), three facts, and beside them what
// integrating it takes. The release's status leads.
export function Hero({ code }: { code: ReactNode }) {
  return (
    // The two columns centred on each other: the pitch, and the code window with its caption inside.
    <section aria-labelledby="hero-title" className="border-b">
      <div data-layout="split" data-align="center" className={cn(CONTAINER, GRID, "gap-y-16 pt-16 pb-20 sm:pt-24 lg:items-center lg:py-28")}>
        <div data-column="left" className={LEFT}>
          <ReleaseBadge />
          {/* On a phone a step smaller, so the claim's second line ("without a custodian") stays
              whole; from 2xl growing with the screen, its column filled by the claim and the lead. */}
          <h1 id="hero-title" className="mt-8 max-w-xl text-display-xs font-semibold text-balance sm:text-display lg:text-display-sm xl:text-display 2xl:max-w-none 2xl:text-display-lg">
            {TAGLINE}
          </h1>
          <p className="mt-7 max-w-xl text-lead-lg text-balance text-body-foreground 2xl:max-w-measure 2xl:text-lead-xl">{unbroken(HERO_SUBHEAD)}</p>
          <div className="mt-10 flex flex-col gap-3 sm:flex-row 2xl:mt-12">
            <DeployButton />
            <Button asChild size="lg" variant="secondary"><a href={LINKS.docs}>Read the docs</a></Button>
          </div>
          {/* Three facts under a rule, each value over its meaning; on a phone, a row each, the
              values in one column and the meanings in the next. */}
          <div className="mt-14 max-w-xl border-t pt-7 2xl:max-w-none">
            <dl data-facts className="grid gap-y-3 sm:grid-cols-3 sm:divide-x">
              {HERO_FACTS.map(({ value, label }) => (
                <div key={label} className="grid grid-cols-[7.5rem_minmax(0,1fr)] items-baseline gap-x-4 sm:grid-cols-1 sm:gap-y-1 sm:px-5 sm:first:pl-0">
                  <dt className="text-sm text-pretty text-muted-foreground">{label}</dt>
                  <dd className="order-first text-xl font-semibold tracking-tight whitespace-nowrap tabular-nums sm:text-2xl lg:text-xl xl:text-2xl">{value}</dd>
                </div>
              ))}
            </dl>
          </div>
        </div>
        {/* The window takes its half to the page's right edge; its code grows a step on a wide screen. */}
        <div data-column="right" className={RIGHT}>{code}</div>
      </div>
    </section>
  );
}

/**
 * The hero's code, an island of its own: one window, a tab for each side of the integration (the
 * WAI-ARIA tabs pattern: arrow keys move between tabs), the shown one's file name and copy button in
 * its header. Radix Tabs is not used here: it writes style attributes into the prerendered HTML,
 * which the CSP's style-src refuses. Without script the window shows the server's code; the tabs
 * and the copy button work once it hydrates.
 */
export function HeroCode() {
  const hydrated = useHydrated();
  const id = useId();
  const [shown, setShown] = useState(0);
  const tabs = useRef<(HTMLButtonElement | null)[]>([]);
  const current = HERO_CODE[shown] ?? HERO_CODE[0];
  const select = (index: number) => {
    const next = (index + HERO_CODE.length) % HERO_CODE.length;
    setShown(next);
    tabs.current[next]?.focus();
  };
  return (
    <figure className="min-w-0">
      <CodeWindow
        footer={
          // The outcome the code leads to, as the webhook it waits for: the brand's dot is the money.
          // Its dot is centred in a box one line tall, so it sits on the first line however the text wraps.
          <figcaption className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-2.5">
            <span aria-hidden="true" className="flex h-[1lh] items-center"><span className="size-2 rounded-full bg-brand" /></span>
            <span>{HERO_CODE_NOTE.before}<code className="font-mono text-mono text-code-foreground">{HERO_CODE_NOTE.code}</code>{HERO_CODE_NOTE.after}</span>
          </figcaption>
        }
        header={
          <>
            <div role="tablist" aria-label="Integration code" className="flex h-full items-stretch gap-5"
              onKeyDown={(event) => {
                if (event.key === "ArrowRight") select(shown + 1);
                else if (event.key === "ArrowLeft") select(shown - 1);
                else return;
                event.preventDefault();
              }}>
              {HERO_CODE.map(({ id: key, label }, index) => (
                <button key={key} ref={(node) => { tabs.current[index] = node; }} type="button" role="tab"
                  id={`${id}-tab-${key}`} aria-controls={`${id}-panel-${key}`} aria-selected={index === shown}
                  tabIndex={index === shown ? 0 : -1} disabled={!hydrated && index !== shown} onClick={() => setShown(index)}
                  className="relative text-sm font-medium text-code-muted transition-colors after:absolute after:inset-x-0 after:bottom-0 after:h-px after:bg-code-foreground after:opacity-0 hover:text-code-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 aria-selected:text-code-foreground aria-selected:after:opacity-100">
                  {label}
                </button>
              ))}
            </div>
            <span className="ml-auto font-mono text-mono text-code-muted">{current?.file}</span>
            {hydrated && current !== undefined
              ? <CopyButton value={current.code} label={`Copy ${current.file}`} className="text-code-muted hover:bg-white/10 hover:text-code-foreground" />
              : <span aria-hidden="true" className="size-8" />}
          </>
        }
      >
        {/* The panels share one grid cell, so the window is as tall as the longer snippet whichever
            is shown; the other is invisible (and so out of the accessibility tree too). */}
        <div className="grid">
          {HERO_CODE.map(({ id: key, file, lines }, index) => (
            <div key={key} role="tabpanel" id={`${id}-panel-${key}`} aria-labelledby={`${id}-tab-${key}`}
              className={cn("col-start-1 row-start-1 min-w-0", index !== shown && "invisible")}>
              {/* On a phone, 12px code in a 16px margin: the snippets' 45-character lines fit 390px;
                  on a wide screen, 14px, in its wider window. */}
              <CodeBody label={file} className="px-4 text-xs/relaxed sm:px-5 sm:text-mono 2xl:px-7 2xl:text-sm/7">
                <HighlightedLines lines={lines} />
              </CodeBody>
            </div>
          ))}
        </div>
      </CodeWindow>
    </figure>
  );
}
