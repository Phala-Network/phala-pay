import { cn } from "@/lib/utils";
import { MONEY, PAYMENT_STEPS } from "../content/site.js";
import { CONTAINER, CONTENT_GAP, DARK_SECTION, Intro, SECTION } from "../siteParts.js";
import { MoneyPath } from "../vignettes/MoneyPath.js";

/** How a payment works: the path the money takes, and the four steps along it. */
export function Money() {
  return (
    <section aria-labelledby="money-title" className={DARK_SECTION}>
      <div className={cn(CONTAINER, SECTION)}>
        <Intro id="money-title" {...MONEY} />
        <div className={CONTENT_GAP}><MoneyPath /></div>
        <ol className={cn(CONTENT_GAP, "grid gap-x-8 gap-y-8 border-t pt-8 sm:grid-cols-2 lg:grid-cols-4 xl:gap-x-10")}>
          {PAYMENT_STEPS.map(({ title, text }, index) => (
            <li key={title}>
              <h3 className="flex items-center gap-3 text-base font-semibold">
                <span aria-hidden="true" className="flex size-6 items-center justify-center rounded-[25%] bg-brand text-sm text-brand-foreground tabular-nums">{index + 1}</span>
                {title}
              </h3>
              <p className="mt-3 max-w-measure text-body-foreground">{text}</p>
            </li>
          ))}
        </ol>
      </div>
    </section>
  );
}
