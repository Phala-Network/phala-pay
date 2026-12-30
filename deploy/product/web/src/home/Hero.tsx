import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { HERO_SUBHEAD, TAGLINE } from "../content/site.js";
import { GRID } from "../layout.js";
import { CONTAINER, GetStartedButton, TEXT_LINK } from "../siteParts.js";
import { unbroken } from "../text.js";
import { SampleCheckout } from "./SampleCheckout.js";

/**
 * The claim and the way to run it, beside the checkout a customer sees; above it below lg.
 * From lg it fills the first screen down to the facts, up to 48rem on a tall one.
 */
export function Hero({ onboard }: { onboard: ReactNode }) {
  return (
    <section aria-labelledby="hero-title">
      <div className={cn(CONTAINER, GRID, "gap-y-12 pt-10 pb-12 sm:pt-16 lg:min-h-[min(48rem,100svh-13rem)] lg:items-center lg:py-12")}>
        <div className="min-w-0 lg:col-span-7">
          <h1 id="hero-title" className="font-heading text-display-xs font-normal [word-spacing:-0.08em] text-balance sm:text-display lg:text-display-lg">{TAGLINE}</h1>
          <p className="mt-6 max-w-[40rem] text-base/7 text-pretty text-body-foreground sm:text-lead">{unbroken(HERO_SUBHEAD)}</p>
          <div className="mt-8 flex flex-wrap items-center gap-3">
            <GetStartedButton />
            {onboard}
            <a href="#demo" className={cn(TEXT_LINK, "inline-flex min-h-11 items-center text-sm sm:px-3")}>See it work</a>
          </div>
        </div>
        <div className="min-w-0 lg:col-span-5"><SampleCheckout /></div>
      </div>
    </section>
  );
}
