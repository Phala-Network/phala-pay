import { cn } from "@/lib/utils";
import { ComparisonCell } from "./ComparisonCell.js";
import { COMPARE_ACCESSED, competitors, dimensions, phalaPay, sources } from "./content/compare.js";
import { ASIDE, GRID, LEFT, MAIN, RIGHT } from "./layout.js";
import { unbroken } from "./text.js";
import { CELLS, CONTAINER, CONTENT_GAP, GetStartedButton, H1, H2, LEAD, PAGE_LEAD_GAP, PAGE_TOP, PHALA_COLUMN, TABLE_FRAME, TEXT_LINK } from "./siteParts.js";
import { Versus } from "./Versus.js";

const vendors = [phalaPay, ...competitors];
const SECTION = "mt-14 scroll-mt-20 md:mt-18 lg:mt-24";

/**
 * From xl, the whole table in its frame: six vendors, ten dimensions, no scrolling, across the
 * page's width (its cells are prose: the wider, the fewer lines each). Phala Pay's column is
 * tinted. Below xl, where six columns would crowd, one provider at a time
 * beside Phala Pay (Versus).
 */
function ComparisonTable() {
  return (
    <div className={cn(TABLE_FRAME, "mt-12 hidden xl:block")}>
      <table className="w-full table-fixed border-collapse text-left text-sm">
        <caption className="sr-only">Phala Pay and five crypto payment services, compared across ten dimensions.</caption>
        <thead>
          <tr className="border-b">
            <th scope="col" className="w-44 py-5 pr-4 pl-5 align-bottom font-medium text-muted-foreground">
              Dimension
            </th>
            {vendors.map(({ id, name }) => (
              <th key={id} scope="col"
                className={cn("px-5 py-5 align-bottom text-base font-semibold", id === phalaPay.id ? PHALA_COLUMN : "text-body-foreground")}>
                {name}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {dimensions.map(({ key, label }) => (
            <tr key={key} className="border-b last:border-b-0">
              <th scope="row" className="py-5 pr-4 pl-5 align-top leading-6 font-medium">
                {label}
              </th>
              {vendors.map((vendor) => (
                <td key={vendor.id} className={cn("px-5 py-5 align-top leading-6 text-balance wrap-break-word", vendor.id === phalaPay.id ? PHALA_COLUMN : "text-body-foreground")}>
                  <ComparisonCell cell={vendor[key]} linkSource />
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

const CONTENTS = [
  { href: "#glance", label: "At a glance" },
  { href: "#fit", label: "Where each fits" },
  { href: "#sources", label: "Sources" },
];

const FIT = [
  { title: "Hosted processors fit better", text: "Nothing to run; a fee per payment; they onboard you. They operate the payment infrastructure for you; settlement and payout options vary by provider." },
  { title: "BTCPay Server fits better", text: "Self-hosted and free; built for Bitcoin. Bitcoin on-chain and Lightning, with community altcoins via plugins." },
  { title: "Phala Pay fits", text: "Self-hosted and free; built for ERC-20 tokens on Ethereum, Base, and other EVM networks, with verifiable attestation. You run your own Phala Cloud instance, RPC providers, and backups. There is no fiat settlement or dashboard; you own compliance." },
];

export function ComparePage() {
  return (
    <main id="top" className={cn(CONTAINER, "flex-1 pb-14 md:pb-18 lg:pb-24", PAGE_TOP)}>
      {/* The split header (src/layout.ts): the title in the left half, the introduction in the
          right, their first lines on one baseline. */}
      <div data-layout="split" className={cn(GRID, "gap-y-6 lg:items-baseline")}>
        <h1 data-column="left" className={cn(H1, LEFT)}>{unbroken("How Phala Pay compares")}</h1>
        <div data-column="right" className={RIGHT}>
          <p className={LEAD}>Custody, fees, chains, speed, and refunds across six ways to accept crypto, each as its vendor states it, with a source for every value.</p>
          <p className={cn(PAGE_LEAD_GAP, "text-sm text-muted-foreground")}>
            Last checked {COMPARE_ACCESSED}. Competitor terms change; check their sites before deciding.
          </p>
        </div>
      </div>
      <nav aria-label="On this page" className="mt-10 border-y lg:mt-12">
        <ul className="flex flex-wrap gap-x-10 text-sm">
          {CONTENTS.map(({ href, label }) => (
            <li key={href}>
              <a href={href} className="inline-flex min-h-14 items-center font-medium text-muted-foreground transition-colors hover:text-foreground">
                {label}
              </a>
            </li>
          ))}
        </ul>
      </nav>

      <section id="glance" aria-labelledby="glance-title" className="mt-10 scroll-mt-20 lg:mt-12">
        <h2 id="glance-title" className={H2}>At a glance</h2>
        <ComparisonTable />
        <Versus phala={phalaPay} others={competitors} dimensions={dimensions} linkSource name="compare-versus" className="mt-10 xl:hidden" />
        <div className="mt-8 grid gap-1.5 text-sm text-muted-foreground">
          <p id="partial-note">(partial): Partially stated by the vendor; see source.</p>
          <p id="not-stated-note">—: Not stated publicly as of {COMPARE_ACCESSED}.</p>
        </div>
      </section>

      <section id="fit" aria-labelledby="fit-title" className={SECTION}>
        <h2 id="fit-title" className={H2}>Where each fits</h2>
        {/* The two alternatives side by side, their texts of a length; under them Phala Pay across
            the grid, its text beside the way to start, on its column's tint. */}
        <div className={cn(CELLS, CONTENT_GAP, "lg:grid-cols-2")}>
          {FIT.map(({ title, text }, index) => {
            const ours = index === FIT.length - 1;
            return (
              <div key={title} className={cn("flex flex-col p-5 sm:p-8", ours && "bg-brand/10 lg:col-span-2 lg:flex-row lg:items-center lg:justify-between lg:gap-12")}>
                <div>
                  <h3 className="text-heading font-medium">{unbroken(title)}</h3>
                  <p className="mt-3 max-w-measure text-pretty text-body-foreground">{unbroken(text)}</p>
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
        <div data-layout="aside" className={cn(GRID, "gap-y-8 lg:items-baseline")}>
          <div data-column="left" className={cn(ASIDE, "lg:sticky lg:top-24")}>
            <h2 id="sources-title" className={H2}>Sources</h2>
            <p className="mt-4 max-w-measure text-sm text-muted-foreground">All accessed {COMPARE_ACCESSED}.</p>
          </div>
          <ol data-column="right" className={cn(MAIN, "list-decimal gap-12 pl-6 text-sm/6 marker:text-muted-foreground marker:tabular-nums md:columns-2")}>
            {sources.map(({ url, title, host }, index) => (
              <li key={url} id={`source-${index + 1}`} className="mb-4 scroll-mt-20 break-inside-avoid pl-1 text-balance">
                <a href={url} className={TEXT_LINK}>{title}</a>
                <span className="text-muted-foreground"> · {host}</span>
              </li>
            ))}
          </ol>
        </div>
      </section>
    </main>
  );
}
