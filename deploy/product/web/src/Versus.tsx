import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { ComparisonCell } from "./ComparisonCell.js";
import type { Dimension, Vendor } from "./content/compare.js";
import { COMPARISON_TABLE } from "./siteParts.js";
import { unbroken } from "./text.js";

/**
 * The line under a name, drawn by its cell: a collapsed border belongs to the table, and stays
 * behind when the names stick.
 */
export const NAMES_RULE = "relative after:absolute after:inset-x-0 after:bottom-0 after:h-px after:bg-border";

/** A provider's name over the product compared, or its former name, where it has one. */
export function VendorName({ name, detail }: Pick<Vendor, "name" | "detail">) {
  return <><span className="block">{unbroken(name)}</span>{detail !== undefined && <span className="block text-sm font-normal text-muted-foreground">{detail}</span>}</>;
}

/**
 * Each provider's column shows while its radio is checked: native radios and CSS `:has()`, so the
 * choice works in the prerendered page, without script. One literal class per provider, which
 * Tailwind generates.
 */
const SHOWN_WHEN_CHOSEN: Record<string, string> = {
  stripe: "group-has-[[data-vendor=stripe]:checked]/versus:table-cell",
  "coinbase-business": "group-has-[[data-vendor=coinbase-business]:checked]/versus:table-cell",
  btcpay: "group-has-[[data-vendor=btcpay]:checked]/versus:table-cell",
  epusdt: "group-has-[[data-vendor=epusdt]:checked]/versus:table-cell",
  bitcart: "group-has-[[data-vendor=bitcart]:checked]/versus:table-cell",
  shkeeper: "group-has-[[data-vendor=shkeeper]:checked]/versus:table-cell",
  nowpayments: "group-has-[[data-vendor=nowpayments]:checked]/versus:table-cell",
  "moonpay-commerce": "group-has-[[data-vendor=moonpay-commerce]:checked]/versus:table-cell",
};

/**
 * On a phone, Phala Pay beside one provider at a time, chosen above the table: two columns, a row
 * per dimension under its name. `name` keeps each instance's radios apart.
 */
export function Versus<K extends string>({ phala, others, dimensions, linkSource, stickyNames = false, name, className, after }: {
  phala: Vendor<K>;
  others: Vendor<K>[];
  dimensions: Dimension<K>[];
  linkSource: boolean;
  /** Keeps the two names under the site's header (h-18) while the table scrolls. */
  stickyNames?: boolean;
  name: string;
  className?: string;
  /** What stands beside a dimension's name: its note's number. */
  after?: (key: K) => ReactNode;
}) {
  const shown = (id: string) => cn("hidden", SHOWN_WHEN_CHOSEN[id]);
  return (
    <div data-markdown="omit" className={cn("group/versus", className)}>
      <fieldset>
        <legend className="text-sm font-medium text-muted-foreground">{unbroken("Compare Phala Pay with")}</legend>
        {/* On a phone, columns of one width, so no button is left on a loose row. */}
        <div className={cn("mt-3 grid gap-2 sm:flex", others.length % 2 === 0 ? "grid-cols-2" : "grid-cols-[auto_auto_auto]")}>
          {others.map(({ id, name: label }, index) => (
            <label key={id}
              className="inline-flex min-h-11 cursor-pointer items-center justify-center border px-2 text-center text-sm sm:px-3 font-medium text-body-foreground transition-colors has-checked:border-foreground has-checked:bg-muted has-checked:text-foreground has-focus-visible:outline-2 has-focus-visible:outline-offset-2 has-focus-visible:outline-ring">
              <input type="radio" name={name} value={id} data-vendor={id} defaultChecked={index === 0} className="sr-only" />
              {label}
            </label>
          ))}
        </div>
      </fieldset>
      <table className={cn(COMPARISON_TABLE, "text-sm", stickyNames ? "mt-5 [&_a]:scroll-mt-40" : "mt-8")}>
        <caption className="sr-only">Phala Pay beside the provider chosen above, a row per dimension.</caption>
        <thead className={cn(stickyNames && "sticky top-18 z-10 bg-background [&_th]:pt-3")}>
          <tr>
            <th scope="col" className={cn(NAMES_RULE, "w-1/2 pr-3 pb-3.5 align-top font-medium after:h-0.5 after:bg-foreground")}>{phala.name}</th>
            {others.map((vendor) => (
              <th key={vendor.id} scope="col" className={cn(shown(vendor.id), NAMES_RULE, "after:h-0.5 pb-3.5 pl-3 align-top lg:pl-4 font-medium text-body-foreground")}><VendorName {...vendor} /></th>
            ))}
          </tr>
        </thead>
        {dimensions.map(({ key, label }) => (
          <tbody key={key}>
            <tr>
              <th scope="rowgroup" colSpan={2} className="pt-6 pb-2 font-normal text-muted-foreground">{label}{after?.(key)}</th>
            </tr>
            <tr className="border-b">
              <td className="pr-3 pb-6 align-top text-foreground"><ComparisonCell cell={phala.cells[key]} linkSource={linkSource} /></td>
              {others.map((vendor) => (
                <td key={vendor.id} className={cn(shown(vendor.id), "pb-6 pl-3 align-top text-body-foreground lg:pl-4")}>
                  <ComparisonCell cell={vendor.cells[key]} linkSource={linkSource} />
                </td>
              ))}
            </tr>
          </tbody>
        ))}
      </table>
    </div>
  );
}
