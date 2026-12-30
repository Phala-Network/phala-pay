import { cn } from "@/lib/utils";
import { ComparisonCell } from "./ComparisonCell.js";
import { COMPARE_ACCESSED, COMPARE_LEAD, FIT, HOSTED, NOT_STATED_NOTE, PARTIAL_NOTE, phalaPay, SELF_HOSTED, sources, type Dimension, type Vendor } from "./content/compare.js";
import { ASIDE, GRID, LEFT, MAIN, RIGHT } from "./layout.js";
import { unbroken } from "./text.js";
import { CELL, CELL_TEXT, CELL_TITLE, CELLS, COMPARISON_TABLE, CONTAINER, CONTENT_GAP, GetStartedButton, H1, H2, LEAD, PHALA_COLUMN, TABLE_FRAME, TEXT_LINK } from "./siteParts.js";
import { VendorName, Versus } from "./Versus.js";

/** The site's section gap, here between parts of one container. */
const SECTION = "scroll-mt-8 py-section";

/**
 * One kind of product beside Phala Pay. From xl, the whole table in its frame: five products, no
 * scrolling, across the page's width (its cells are prose: the wider, the fewer lines each), Phala
 * Pay's column tinted. Below xl, where five columns would crowd, one product at a time beside Phala
 * Pay (Versus).
 */
function Comparison<K extends string>({ id, title, phala, others, dimensions, note }: {
  id: string; title: string; phala: Vendor<K>; others: Vendor<K>[]; dimensions: Dimension<K>[]; note: string;
}) {
  const vendors = [phala, ...others];
  return (
    <section id={id} aria-labelledby={`${id}-title`} className={SECTION}>
      <h2 id={`${id}-title`} className={H2}>{title}</h2>
      <div className={cn(TABLE_FRAME, CONTENT_GAP, "hidden xl:block")}>
        <table className={cn(COMPARISON_TABLE, "text-sm")}>
          <caption className="sr-only">{title}: {vendors.map(({ name }) => name).join(", ")}, compared across {dimensions.length} dimensions.</caption>
          <thead>
            <tr className="border-b">
              <th scope="col" className="w-40 px-4 py-7 align-top font-medium text-muted-foreground">
                Dimension
              </th>
              {vendors.map((vendor) => (
                <th key={vendor.id} scope="col"
                  className={cn("px-4 py-7 align-top font-medium", vendor.id === phala.id ? PHALA_COLUMN : "text-body-foreground")}>
                  <VendorName {...vendor} />
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {dimensions.map(({ key, label }) => (
              <tr key={key} className="border-b last:border-b-0">
                <th scope="row" className="px-4 py-7 align-top font-medium">
                  {label}
                </th>
                {vendors.map((vendor) => (
                  <td key={vendor.id} className={cn("px-4 py-7 align-top wrap-break-word", vendor.id === phala.id ? PHALA_COLUMN : "text-body-foreground")}>
                    <ComparisonCell cell={vendor.cells[key]} linkSource />
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <Versus phala={phala} others={others} dimensions={dimensions} linkSource name={`${id}-versus`} className="mt-12 xl:hidden" />
      <p className="mt-8 text-sm text-muted-foreground">{unbroken(note)}</p>
    </section>
  );
}

const CONTENTS = [
  { href: "#self-hosted", label: "Self-hosted software" },
  { href: "#hosted", label: "Hosted services" },
  { href: "#fit", label: "Where each fits" },
  { href: "#sources", label: "Sources" },
];

export function ComparePage() {
  return (
    <main id="top" className={cn(CONTAINER, "flex-1 pt-section")}>
      {/* The split header (src/layout.ts): the title in the left half, the introduction in the
          right, their first lines on one baseline. */}
      <div data-layout="split" className={cn(GRID, "lg:items-baseline")}>
        <h1 data-column="left" className={cn(H1, LEFT)}>{unbroken("How Phala Pay compares")}</h1>
        <div data-column="right" className={RIGHT}>
          <p className={cn(LEAD, "lg:mt-0")}>{unbroken(COMPARE_LEAD)}</p>
          <p className="mt-4 text-sm text-muted-foreground">
            Last checked {COMPARE_ACCESSED}. Competitor terms change; check their sites before deciding.
          </p>
        </div>
      </div>
      <nav aria-label="On this page" className={cn(CONTENT_GAP, "border-y")}>
        <ul className="flex flex-wrap gap-x-10 text-sm">
          {CONTENTS.map(({ href, label }) => (
            <li key={href}>
              <a href={href} className="inline-flex min-h-16 items-center font-medium text-muted-foreground transition-colors hover:text-foreground">
                {label}
              </a>
            </li>
          ))}
        </ul>
      </nav>

      <Comparison id="self-hosted" title="Self-hosted software" phala={phalaPay} others={SELF_HOSTED.vendors} dimensions={SELF_HOSTED.dimensions} note={NOT_STATED_NOTE} />
      <Comparison id="hosted" title="Hosted services" phala={phalaPay} others={HOSTED.vendors} dimensions={HOSTED.dimensions} note={PARTIAL_NOTE} />

      <section id="fit" aria-labelledby="fit-title" className={SECTION}>
        <h2 id="fit-title" className={H2}>Where each fits</h2>
        {/* The three alternatives side by side; under them Phala Pay across
            the grid, its text beside the way to start, on its column's tint. */}
        <div className={cn(CELLS, CONTENT_GAP, "lg:grid-cols-3")}>
          {FIT.map(({ title, text }, index) => {
            const ours = index === FIT.length - 1;
            return (
              <div key={title} className={cn("flex flex-col", CELL, ours && "bg-brand/10 lg:col-span-3 lg:flex-row lg:items-center lg:justify-between lg:gap-12")}>
                <div className="min-w-0">
                  <h3 className={CELL_TITLE}>{unbroken(title)}</h3>
                  <p className={CELL_TEXT}>{unbroken(text)}</p>
                </div>
                {ours && (
                  <div className="mt-6 shrink-0 lg:mt-0"><GetStartedButton /></div>
                )}
              </div>
            );
          })}
        </div>
      </section>

      <section id="sources" aria-labelledby="sources-title" className={SECTION}>
        {/* The aside (src/layout.ts), as the FAQ's: the heading stays in view beside the list. */}
        <div data-layout="aside" className={cn(GRID, "gap-y-12 lg:items-baseline")}>
          <div data-column="left" className={cn(ASIDE, "lg:sticky lg:top-24")}>
            <h2 id="sources-title" className={H2}>Sources</h2>
            <p className="mt-5 text-sm text-muted-foreground">All accessed {COMPARE_ACCESSED}.</p>
          </div>
          <ol data-column="right" className={cn(MAIN, "list-decimal gap-12 pl-6 text-sm marker:text-muted-foreground marker:tabular-nums md:columns-2")}>
            {sources.map(({ url, title, host }, index) => (
              <li key={url} id={`source-${index + 1}`} className="mb-4 scroll-mt-20 break-inside-avoid">
                <a href={url} className={TEXT_LINK}>{title}</a>
                <span className="text-muted-foreground">{"\u00a0·"} {host}</span>
              </li>
            ))}
          </ol>
        </div>
      </section>
    </main>
  );
}
