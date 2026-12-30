import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { HERO_SUBHEAD, TAGLINE } from "../content/site.js";
import { MoneyPath } from "../pictures/MoneyPath.js";
import { CONTAINER, GetStartedButton, LEAD, TEXT_LINK } from "../siteParts.js";
import { unbroken } from "../text.js";

/** The claim across the page, what it is over the way to run it, and the picture of it: where the money goes. */
export function Hero({ onboard }: { onboard: ReactNode }) {
  return (
    <section aria-labelledby="hero-title">
      <div className={cn(CONTAINER, "pt-section pb-10")}>
        <h1 id="hero-title" className="font-heading text-display-xs font-normal [word-spacing:-0.08em] sm:text-display lg:text-display-lg">{TAGLINE}</h1>
        <p className={LEAD}>{unbroken(HERO_SUBHEAD)}</p>
        <div className="mt-7 flex flex-wrap items-center gap-3">
          <GetStartedButton />
          {onboard}
          <a href="#demo" className={cn(TEXT_LINK, "inline-flex min-h-11 items-center text-sm sm:px-3")}>See it work</a>
        </div>
        <MoneyPath className="mt-10" />
      </div>
    </section>
  );
}
