import { ChevronDown } from "lucide-react";
import { cn } from "@/lib/utils";
import { FAQ } from "../content/site.js";
import { ASIDE, GRID, MAIN } from "../layout.js";
import { CONTAINER, H2, ICON, LEAD, LINKS, SECTION, TEXT_LINK } from "../siteParts.js";
import { unbroken } from "../text.js";

/**
 * The questions, each answer folded under it natively, the first open (no script, so it works
 * before and without hydration), in two thirds of the grid; their heading in the first third, its
 * first line on the first question's baseline, staying in view beside them from lg.
 */
export function Faq() {
  return (
    <section aria-labelledby="faq-title">
      <div className={cn(CONTAINER, SECTION)}>
        <div data-layout="aside" className={cn(GRID, "gap-y-10 lg:items-baseline")}>
          <div data-column="left" className={cn(ASIDE, "lg:sticky lg:top-24")}>
            <h2 id="faq-title" className={H2}>Questions, answered plainly</h2>
            <p className={cn(LEAD, "mt-5")}>
              Not answered here? Read the <a className={TEXT_LINK} href={LINKS.docs}>documentation</a> or ask on <a className={TEXT_LINK} href={LINKS.issues}>GitHub</a>.
            </p>
          </div>
          <div data-column="right" className={cn(MAIN, "border-y")}>
            {FAQ.map(({ question, answer }, index) => (
              <details key={question} open={index === 0} className="group border-b last:border-b-0">
                <summary className="flex min-h-18 cursor-pointer list-none items-center justify-between gap-8 py-6 text-base font-medium sm:text-lg [&::-webkit-details-marker]:hidden">
                  <span className="text-balance">{unbroken(question)}</span>
                  <ChevronDown {...ICON} className="size-5 shrink-0 text-muted-foreground group-open:rotate-180 motion-safe:transition-transform" />
                </summary>
                <p className="max-w-measure pb-8 text-base/7 text-pretty text-body-foreground sm:pr-14">{unbroken(answer)}</p>
              </details>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}
