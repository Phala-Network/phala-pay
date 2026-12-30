import { cn } from "@/lib/utils";
import { MONEY, PAYMENT_STEPS } from "../content/site.js";
import { CONTAINER, Intro, SECTION, Steps } from "../siteParts.js";

/** How a payment works, in its four steps. */
export function Money() {
  return (
    <section aria-labelledby="money-title">
      <div className={cn(CONTAINER, SECTION)}>
        <Intro id="money-title" {...MONEY} />
        <Steps items={PAYMENT_STEPS} className="sm:grid-cols-2 xl:grid-cols-4" />
      </div>
    </section>
  );
}
