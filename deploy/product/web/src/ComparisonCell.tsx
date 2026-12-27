import { sources, type Cell } from "./content/compare.js";
import { unbroken } from "./text.js";

/**
 * A comparison value as its source states it: "(partial)" where the vendor states it only in part,
 * "—" where it is not stated. On /compare, with its source's number linked to the list of sources.
 */
export function ComparisonCell({ cell, linkSource }: { cell: Cell; linkSource: boolean }) {
  if (cell.status === "not-stated") {
    return linkSource ? <span aria-describedby="not-stated-note">—</span> : <span className="text-muted-foreground">Not stated</span>;
  }
  const sourceNumber = sources.findIndex(({ url }) => url === cell.source) + 1;
  const text = cell.text.trimEnd();
  const partial = cell.status === "partially";
  // The source number never starts a line of its own: it stays with the "(partial)" note, or
  // without one, with the text's last word, and a short last word ("in", "idle") with the word
  // before it. The note itself may wrap to the next line.
  const ending = partial ? "" : /(?:\S+ )?\S{1,4}$|\S+$/.exec(text)?.[0] ?? "";
  return (
    <>
      {unbroken(text.slice(0, text.length - ending.length))}
      {partial && " "}
      <span className="whitespace-nowrap">
        {unbroken(ending)}
        {partial && <span className="text-body-foreground">(partial)</span>}
        {linkSource && sourceNumber > 0 && (
          <sup className="ml-0.5">
            {/* Padding makes the target at least 24px each way (WCAG 2.5.8) and moves nothing: an
                inline box's vertical padding takes clicks but no layout, and its negative margin
                gives back the width its padding adds beyond 4px a side. */}
            <a href={`#source-${sourceNumber}`} aria-label={`Source ${sourceNumber}`}
              className="-mx-1.25 rounded-sm px-2.25 py-1.5 text-xs text-body-foreground tabular-nums underline decoration-foreground/30 underline-offset-2 hover:text-foreground hover:decoration-foreground">
              {sourceNumber}
            </a>
          </sup>
        )}
      </span>
    </>
  );
}
