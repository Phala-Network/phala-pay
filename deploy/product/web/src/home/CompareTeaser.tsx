import { ArrowRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { ComparisonCell } from "../ComparisonCell.js";
import { TEASER, TEASER_OTHERS } from "../content/compare.js";
import { CONTAINER, CONTENT_GAP, ICON, Intro, NUDGE, PHALA_CELL, PHALA_COLUMN, SECTION, TABLE_FRAME } from "../siteParts.js";
import { Versus } from "../Versus.js";

/** Names in prose: "A, B, and C". */
const list = new Intl.ListFormat("en", { type: "conjunction" });

/**
 * The comparison's summary: from lg a framed table, Phala Pay's column set apart; below lg, Phala Pay
 * beside one provider at a time.
 */
export function CompareTeaser() {
  const [phala, ...others] = TEASER.vendors;
  const more = (
    <Button asChild variant="secondary" className="group">
      <a href="/compare">See the full comparison<ArrowRight {...ICON} className={NUDGE} /></a>
    </Button>
  );
  return (
    <section aria-labelledby="compare-title">
      <div className={cn(CONTAINER, SECTION)}>
        {/* The summary across the grid, the way to the full comparison at its right edge. */}
        <div className="flex flex-wrap items-end justify-between gap-x-8 gap-y-6">
          <Intro id="compare-title" title="How it compares." tail="As each vendor states it."
            lead={<>The full comparison adds {list.format(TEASER_OTHERS)}, with a source for every value.</>} />
          <div className="hidden lg:block">{more}</div>
        </div>
        <div className={cn(TABLE_FRAME, CONTENT_GAP, "hidden lg:block")}>
          {/* Four equal columns, on the grid's quarters: the dimension, then each provider. */}
          <table className="w-full table-fixed border-collapse text-left">
            <caption className="sr-only">{list.format(TEASER.vendors.map(({ name }) => name))} on {TEASER.dimensions.length} dimensions.</caption>
            <colgroup>
              <col className="w-1/4" />
              {TEASER.vendors.map(({ id }) => <col key={id} className="w-1/4" />)}
            </colgroup>
            <thead>
              <tr className="border-b bg-surface">
                <td />
                {TEASER.vendors.map(({ id, name }) => (
                  <th key={id} scope="col" className={cn("px-8 py-5 align-bottom text-base font-semibold", id === phala?.id ? PHALA_COLUMN : "text-body-foreground")}>
                    {name}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {TEASER.dimensions.map(({ key, label }) => (
                <tr key={key} className="border-b last:border-b-0">
                  <th scope="row" className="px-8 py-6 align-top text-base/7 font-medium">{label}</th>
                  {TEASER.vendors.map((vendor) => (
                    <td key={vendor.id} className={cn("px-8 py-6 align-top text-base/7 text-balance", vendor.id === phala?.id ? PHALA_CELL : "text-body-foreground")}>
                      <ComparisonCell cell={vendor[key]} linkSource={false} />
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {phala !== undefined && (
          <Versus phala={phala} others={others} dimensions={TEASER.dimensions} linkSource={false} name="teaser-versus" className="mt-12 lg:hidden" />
        )}
        <div className="mt-10 lg:hidden">{more}</div>
      </div>
    </section>
  );
}
