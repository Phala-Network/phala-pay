import { ArrowRight } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { DEVELOPERS, FEATURES, SDKS } from "../content/site.js";
import { ASIDE, GRID, MAIN } from "../layout.js";
import { FEATURE_PICTURES } from "../pictures/features.js";
import { CELL, CELL_TITLE, CELLS, CONTAINER, CONTENT_GAP, ICON, Intro, LINKS, SECTION, TEXT_LINK } from "../siteParts.js";
import { unbroken } from "../text.js";

/** What integrating it takes: the packages beside the code that uses them, then what they do for you. */
export function Developers({ code }: { code: ReactNode }) {
  return (
    <section aria-labelledby="developers-title">
      <div className={cn(CONTAINER, SECTION)}>
        <div className={cn(GRID, "gap-y-10")}>
          <div className={ASIDE}>
            <Intro id="developers-title" {...DEVELOPERS} />
            <ul className="mt-7 divide-y border-y">
              {SDKS.map(({ name, use, href }) => (
                <li key={name}>
                  <a href={href} className="flex min-h-16 items-center justify-between gap-4 py-3 hover:underline hover:underline-offset-4">
                    <span><span className="block font-mono text-mono font-medium">{name}</span><span className="mt-0.5 block text-sm text-muted-foreground">{use}</span></span>
                    <ArrowRight {...ICON} className="size-4 shrink-0 text-muted-foreground" />
                  </a>
                </li>
              ))}
            </ul>
            <p className="mt-6 text-sm text-body-foreground">
              Read the <a className={TEXT_LINK} href={LINKS.integration}>integration guide</a> or the <a className={TEXT_LINK} href={LINKS.reference}>API reference</a>.
            </p>
          </div>
          <div className={MAIN}>{code}</div>
        </div>
        <ul className={cn(CELLS, CONTENT_GAP, "lg:grid-cols-2")}>
          {FEATURES.map(({ picture, title, text, href, link }) => {
            const Picture = FEATURE_PICTURES[picture];
            return (
              <li key={title} data-feature className="flex flex-col">
                <Picture />
                <div className={cn(CELL, "flex flex-1 flex-col")}>
                  <h3 className={CELL_TITLE}>{unbroken(title)}</h3>
                  <p className="mt-2 max-w-measure text-body-foreground">{unbroken(text)}</p>
                  <a href={href} className="mt-auto inline-flex min-h-11 items-center gap-1.5 self-start pt-3 text-sm font-medium hover:underline hover:underline-offset-4">
                    {link}<ArrowRight {...ICON} className="size-4" />
                  </a>
                </div>
              </li>
            );
          })}
        </ul>
      </div>
    </section>
  );
}
