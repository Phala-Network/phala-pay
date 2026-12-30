import { cn } from "@/lib/utils";
import { ComparisonCell, SourceNumbers } from "./ComparisonCell.js";
import { COMPARE_ACCESSED, COMPARE_LEAD, FIT, HOSTED, notes, phalaPay, SELF_HOSTED, sources, type Comparison, type Vendor } from "./content/compare.js";
import { ASIDE, GRID, LEFT, MAIN, RIGHT } from "./layout.js";
import { unbroken } from "./text.js";
import { CELL, CELL_TEXT, CELL_TITLE, CELLS, COMPARISON_TABLE, CONTAINER, CONTENT_GAP, GetStartedButton, H1, H2, LEAD, PHALA_COLUMN, TABLE_FRAME, TEXT_LINK } from "./siteParts.js";
import { NAMES_RULE, VendorName, Versus } from "./Versus.js";

/** The site's section gap, here between parts of one container. */
const SECTION = "scroll-mt-8 py-section";
/** The full table's names, under the site's header (h-18). Opaque, under Phala Pay's tint. */
const STICKY_NAMES = "sticky top-18 z-10 bg-card";

/**
 * One kind of product beside Phala Pay. From xl, the whole table in its frame, five products across
 * the page's width, Phala Pay's column tinted; below xl, where five columns would crowd, one product
 * at a time beside Phala Pay (Versus). Under it, what its short answers leave out: numbered notes,
 * which the rows they belong to name. In both layouts the products' names stay under the site's
 * header while the table scrolls.
 */
function ComparisonSection<K extends string>({ phala, comparison }: { phala: Vendor<K>; comparison: Comparison<K> }) {
  const { id, title, vendors: others, dimensions, remark, legend } = comparison;
  const vendors = [phala, ...others];
  const noted = notes(comparison, phala);
  const noteLink = (key: K) => {
    const number = noted.findIndex((note) => note.key === key) + 1;
    return number === 0 ? null : (
      <a href={`#${id}-note-${number}`} aria-label={`Note ${number}, on ${title.toLowerCase()}`}
        className="ml-2 inline-block py-0.5 text-sm xl:mt-1 xl:ml-0 xl:block font-normal whitespace-nowrap text-muted-foreground underline-offset-4 hover:text-foreground hover:underline focus-visible:text-foreground focus-visible:underline">
        Note {number}
      </a>
    );
  };
  return (
    <section id={id} aria-labelledby={`${id}-title`} className={SECTION}>
      <h2 id={`${id}-title`} className={H2}>{title}</h2>
      <div className={cn(TABLE_FRAME, CONTENT_GAP, "hidden xl:block")}>
        <table className={COMPARISON_TABLE}>
          <caption className="sr-only">{title}: {vendors.map(({ name }) => name).join(", ")}, compared across {dimensions.length} dimensions.</caption>
          <thead className={STICKY_NAMES}>
            <tr>
              <th scope="col" className={cn(NAMES_RULE, "w-60 px-6 py-6 align-top text-sm font-medium text-muted-foreground")}>
                Dimension
              </th>
              {vendors.map((vendor) => (
                <th key={vendor.id} scope="col" className={cn(NAMES_RULE, "px-5 py-6 align-top font-medium", vendor.id === phala.id && PHALA_COLUMN)}>
                  <VendorName {...vendor} />
                </th>
              ))}
            </tr>
          </thead>
          {/* A link reached by keyboard stops below the names, not under them. */}
          <tbody className="[&_a]:scroll-mt-48">
            {dimensions.map(({ key, label }) => (
              <tr key={key} className="border-b last:border-b-0">
                <th scope="row" className="px-6 py-6 align-top font-normal text-body-foreground">{label}{noteLink(key)}</th>
                {vendors.map((vendor) => (
                  <td key={vendor.id} className={cn("px-5 py-6 align-top wrap-break-word", vendor.id === phala.id && PHALA_COLUMN)}>
                    <ComparisonCell cell={vendor.cells[key]} linkSource />
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <Versus phala={phala} others={others} dimensions={dimensions} linkSource stickyNames name={`${id}-versus`} className="mt-12 xl:hidden" after={noteLink} />
      <div className="mt-8 space-y-3 text-sm text-body-foreground">
        <p>{unbroken(remark.text)}<SourceNumbers cited={remark.sources} /></p>
        {legend !== undefined && <p>{unbroken(legend)}</p>}
      </div>
      <h3 className={cn(CELL_TITLE, "mt-12")}>Notes</h3>
      <ol className="mt-6 list-decimal gap-12 pl-6 text-sm text-body-foreground marker:text-muted-foreground marker:tabular-nums md:columns-2">
        {noted.map(({ key, label, items }, index) => (
          <li key={key} id={`${id}-note-${index + 1}`} className="mb-6 scroll-mt-20 break-inside-avoid pl-1">
            <span className="font-medium text-foreground">{label}</span>
            {items.map(({ name, text }) => <p key={name} className="mt-1.5"><span className="font-medium">{unbroken(name)}:</span> {unbroken(text)}.</p>)}
          </li>
        ))}
      </ol>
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
        <ul className="grid grid-cols-2 gap-x-6 text-sm sm:flex sm:gap-x-10">
          {CONTENTS.map(({ href, label }) => (
            <li key={href}>
              <a href={href} className="inline-flex min-h-12 items-center font-medium sm:min-h-16 text-muted-foreground transition-colors hover:text-foreground">
                {label}
              </a>
            </li>
          ))}
        </ul>
      </nav>

      <ComparisonSection phala={phalaPay} comparison={SELF_HOSTED} />
      <ComparisonSection phala={phalaPay} comparison={HOSTED} />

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
