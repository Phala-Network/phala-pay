import { ArrowRight } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { DEVELOPERS, SDKS } from "../content/site.js";
import { ASIDE, GRID, MAIN } from "../layout.js";
import { CONTAINER, ICON, Intro, LINKS, NUDGE, SECTION, TEXT_LINK } from "../siteParts.js";

/** What integrating it takes: the packages, beside the code that uses them. */
export function Developers({ code }: { code: ReactNode }) {
  return (
    <section aria-labelledby="developers-title" className="border-t">
      <div className={cn(CONTAINER, SECTION)}>
        <div className={cn(GRID, "gap-y-10")}>
          <div className={cn(ASIDE, "lg:sticky lg:top-24 lg:self-start")}>
            {/* The heading into the gutter from 2xl, where its second line is a few pixels wider than its column. */}
            <div className="2xl:[&_h2]:-mr-8"><Intro id="developers-title" {...DEVELOPERS} /></div>
            <ul className="mt-10 divide-y border-y">
              {SDKS.map(({ name, use, href }) => (
                <li key={name}>
                  <a href={href} className="group flex min-h-18 items-center justify-between gap-4 py-3">
                    <span><span className="block font-mono text-sm font-medium">{name}</span><span className="mt-0.5 block text-sm text-muted-foreground">{use}</span></span>
                    <ArrowRight {...ICON} className={cn("size-4 text-muted-foreground", NUDGE)} />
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
      </div>
    </section>
  );
}
