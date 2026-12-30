import { cn } from "@/lib/utils";
import { MONEY, PAYMENT_STEPS } from "../content/site.js";
import { CELLS, CONTAINER, CONTENT_GAP, Intro, SECTION } from "../siteParts.js";

/** How a payment works: its four steps, joined in one frame. */
export function Money() {
  return (
    <section aria-labelledby="money-title">
      <div className={cn(CONTAINER, SECTION)}>
        <Intro id="money-title" {...MONEY} />
        <ol className={cn(CELLS, CONTENT_GAP, "sm:grid-cols-2 lg:grid-cols-4")}>
          {PAYMENT_STEPS.map(({ title, text }, index) => (
            <li key={title} className="p-5 sm:p-6 lg:p-8">
              <h3 className="text-heading font-medium"><span className="mr-2 text-muted-foreground tabular-nums">{index + 1}</span>{title}</h3>
              <p className="mt-2 text-body-foreground">{text}</p>
            </li>
          ))}
        </ol>
      </div>
    </section>
  );
}
