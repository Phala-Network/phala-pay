import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { HERO_SUBHEAD, TAGLINE } from "../content/site.js";
import { GRID } from "../layout.js";
import { CONTAINER, DeployButton, LINKS, ReleaseBadge } from "../siteParts.js";
import { unbroken } from "../text.js";
import { HeroScene } from "../vignettes/HeroScene.js";

/** The claim and the way to run it, beside the product at work; under it below xl, where the scene needs the width. */
export function Hero() {
  return (
    <section aria-labelledby="hero-title">
      <div className={cn(CONTAINER, GRID, "gap-y-12 pt-14 pb-16 sm:pt-20 xl:items-center xl:py-10 2xl:py-16")}>
        <div className="min-w-0 lg:col-span-12 xl:col-span-5">
          <h1 id="hero-title" className="max-w-2xl text-display-xs font-semibold text-balance sm:text-display xl:text-display-lg">{TAGLINE}</h1>
          <p className="mt-6 max-w-xl text-lead text-balance text-body-foreground sm:text-lead-lg">{unbroken(HERO_SUBHEAD)}</p>
          <div className="mt-9 flex flex-col gap-3 sm:flex-row">
            <DeployButton />
            <Button asChild size="lg" variant="secondary"><a href={LINKS.docs}>Read the docs</a></Button>
          </div>
          <ReleaseBadge className="mt-8" />
        </div>
        <div className="min-w-0 lg:col-span-12 xl:col-span-7"><HeroScene /></div>
      </div>
    </section>
  );
}
