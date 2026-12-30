import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { HERO_SUBHEAD, TAGLINE } from "../content/site.js";
import { GRID, LEFT, RIGHT } from "../layout.js";
import { MoneyPath } from "../pictures/MoneyPath.js";
import { CONTAINER, GetStartedButton, TEXT_LINK } from "../siteParts.js";
import { unbroken } from "../text.js";

/** The claim across the page, what it is beside the way to run it, and the picture of it: where the money goes. */
export function Hero({ onboard }: { onboard: ReactNode }) {
  return (
    <section aria-labelledby="hero-title">
      <div className={cn(CONTAINER, "pt-10 pb-10 sm:pt-14 lg:pt-12")}>
        <h1 id="hero-title" className="font-heading text-display-xs font-normal [word-spacing:-0.08em] text-balance sm:text-display lg:text-display-lg">{TAGLINE}</h1>
        <div className={cn(GRID, "mt-5 gap-y-7 lg:items-center")}>
          <p className={cn(LEFT, "max-w-[40rem] text-base/7 text-balance text-body-foreground sm:text-lead")}>{unbroken(HERO_SUBHEAD)}</p>
          <div className={cn(RIGHT, "flex flex-wrap items-center gap-3")}>
            <GetStartedButton />
            {onboard}
            <a href="#demo" className={cn(TEXT_LINK, "inline-flex min-h-11 items-center text-sm sm:px-3")}>See it work</a>
          </div>
        </div>
        <MoneyPath className="mt-10" />
      </div>
    </section>
  );
}
