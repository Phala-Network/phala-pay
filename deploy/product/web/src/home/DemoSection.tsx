import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { DEMO_LEAD, DEMO_STATUS, DEMO_TAIL, DEMO_TITLE } from "../content/site.js";
import { CONTAINER, CONTENT_GAP, Intro, SECTION } from "../siteParts.js";

/**
 * The live demo on a band of its own: its heading and status, then the product itself, prerendered.
 * A link to it (/#demo) opens at its heading.
 */
export function DemoSection({ island }: { island: ReactNode }) {
  return (
    <section aria-labelledby="demo-title" className="border-y bg-surface">
      <div className={cn(CONTAINER, SECTION)}>
        <div id="demo" className="flex scroll-mt-24 flex-wrap items-end justify-between gap-x-8 gap-y-6">
          <Intro id="demo-title" title={DEMO_TITLE} tail={DEMO_TAIL} lead={DEMO_LEAD} />
          <p className="inline-flex h-8 items-center gap-2 rounded-full border bg-card px-3 text-sm font-medium text-body-foreground shadow-card">
            <span aria-hidden="true" className="size-2 rounded-full bg-brand ring-1 ring-foreground/25" />
            {DEMO_STATUS}
          </p>
        </div>
        {/* The demo, prerendered (its island, src/DemoIsland.tsx): both panels are in the page as it
            arrives, so nothing moves when the demo hydrates. Without script it cannot work, so it
            is not shown; a note says why. */}
        <noscript><p className={cn(CONTENT_GAP, "rounded-xl border border-dashed px-5 py-4 text-sm text-muted-foreground")}>The demo needs JavaScript.</p></noscript>
        {island}
      </div>
    </section>
  );
}

/** The demo's island root: under the introduction, and not shown where script cannot run it. */
export const DEMO_ROOT = cn(CONTENT_GAP, "noscript:hidden");
