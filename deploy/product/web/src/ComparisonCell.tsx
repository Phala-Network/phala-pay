import { sources, type Cell } from "./content/compare.js";
import { unbroken } from "./text.js";

/** The numbers of `cited` in the page's list of sources, small and quiet, each a link to its entry. */
export function SourceNumbers({ cited }: { cited: readonly string[] }) {
  return cited.map((url, index) => {
    const number = sources.findIndex((source) => source.url === url) + 1;
    return (
      <sup key={url} className={index === 0 ? "ml-1" : "ml-1.5"}>
        {/* Padding makes the target at least 24px each way (WCAG 2.5.8) and moves nothing: an
            inline box's vertical padding takes clicks but no layout, and its negative margin
            gives back the width its padding adds. */}
        <a href={`#source-${number}`} aria-label={`Source ${number}`}
          className="-mx-2.25 px-2.25 py-1.5 text-xs font-normal text-muted-foreground tabular-nums underline-offset-4 hover:text-foreground hover:underline focus-visible:text-foreground focus-visible:underline">
          {number}
        </a>
      </sup>
    );
  });
}

/**
 * A comparison's value: the answer, with its sources' numbers on /compare, and what qualifies it on
 * a quiet second line.
 */
export function ComparisonCell({ cell, linkSource }: { cell: Cell; linkSource: boolean }) {
  const { answer, detail, sources: cited } = cell;
  // The first number never starts a line of its own: it stays with the answer's last word.
  const last = /\S+$/.exec(answer)?.[0] ?? "";
  return (
    <>
      <span className="block text-base font-medium text-foreground">
        {unbroken(answer.slice(0, answer.length - last.length))}
        <span className="whitespace-nowrap">{unbroken(last)}{linkSource && <SourceNumbers cited={cited} />}</span>
      </span>
      {detail !== undefined && <span className="mt-1 block text-sm text-muted-foreground">{unbroken(detail)}</span>}
    </>
  );
}
