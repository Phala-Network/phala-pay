import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { HERO_SUBHEAD, TAGLINE } from "../content/site.js";
import { GRID, LEFT, RIGHT } from "../layout.js";
import { CONTAINER, DeployButton, LINKS } from "../siteParts.js";
import { unbroken } from "../text.js";
import { HeroDrawing } from "../vignettes/HeroDrawing.js";

/**
 * The claim and the way to run it, beside one drawing of where the money goes; under it below lg.
 * From lg it fills the first screen down to the facts, up to 48rem on a tall one.
 */
export function Hero() {
  return (
    <section aria-labelledby="hero-title">
      <div className={cn(CONTAINER, GRID, "gap-y-10 pt-10 pb-12 sm:pt-16 lg:min-h-[min(48rem,100svh-13rem)] lg:items-center lg:py-12")}>
        <div className={LEFT}>
          <h1 id="hero-title" className="font-heading text-display-xs font-normal [word-spacing:-0.08em] text-balance sm:text-display lg:text-display-lg">{TAGLINE}</h1>
          <p className="mt-6 max-w-[40rem] text-base/7 text-pretty text-body-foreground sm:text-lead">{unbroken(HERO_SUBHEAD)}</p>
          <div className="mt-8 flex flex-wrap gap-3">
            <DeployButton />
            <Button asChild size="lg" variant="secondary"><a href={LINKS.docs}>Read the docs</a></Button>
          </div>
        </div>
        <div className={RIGHT}><HeroDrawing /></div>
      </div>
    </section>
  );
}
