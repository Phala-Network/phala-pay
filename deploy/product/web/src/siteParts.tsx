// What the site's sections, header, footer, and pages share: links, widths, type, and the brand.
import { ArrowRight } from "lucide-react";
import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { unbroken } from "./text.js";

export const REPO = "https://github.com/Phala-Network/phala-pay";
export const LINKS = {
  repo: REPO,
  // The docs and the API reference, rendered on this site from the repository (/docs, /reference).
  docs: "/docs",
  overview: "/docs/overview",
  integration: "/docs/integration",
  selfHosting: "/docs/self-hosting",
  /** The five steps from deploying an instance to going live. */
  start: "/docs/quickstart",
  // The guide's one-command deploy to your own Phala Cloud workspace.
  deploy: "/docs/self-hosting#one-command-deploy",
  reference: "/reference",
  changelog: "/docs/changelog",
  license: `${REPO}/blob/main/LICENSE`,
  /** The site's own page; the repository's policy is `policy`. */
  security: "/security",
  policy: `${REPO}/blob/main/SECURITY.md`,
  disclosure: `${REPO}/blob/main/SECURITY.md#reporting-a-vulnerability`,
  issues: `${REPO}/issues`,
};

/**
 * The page's content, for every section and the header and footer, so all share both edges: the
 * viewport less a gutter on each side (`--spacing-gutter`), up to 1400px (`--container-page`),
 * centred on a wider screen. Inside it, the 12-column grid of src/layout.ts; text fills the width of
 * its own container, up to what stands beside it.
 */
export const CONTAINER = "mx-auto w-full max-w-[calc(var(--container-page)+2*var(--spacing-gutter))] px-gutter";
/** Every page's H1 but the home page's. */
export const H1 = "font-heading text-title-md font-normal sm:text-title-lg";
/** Every H2. */
export const H2 = "font-heading text-title-sm font-normal sm:text-title";
/** A page's or a section's introduction under its title. */
export const LEAD = "mt-5 text-lead text-body-foreground";
/** A cell's title: every card, step, question, and row that has one. */
export const CELL_TITLE = "text-heading font-medium";
/** One rhythm for every section and every page's top, set apart by space alone (`--spacing-section`). */
export const SECTION = "py-section";
/** The one distance from a section introduction to its content. */
export const CONTENT_GAP = "mt-12";
export const ICON = { "aria-hidden": true, strokeWidth: 1.75 } as const;
/** An inline text link, in the text's colour. */
export const TEXT_LINK = "font-medium text-foreground underline decoration-foreground/30 underline-offset-4 transition-colors hover:decoration-foreground";
/** An arrow that leads a link or button on, nudged on hover where motion is welcome. */
export const NUDGE = "motion-safe:transition-transform motion-safe:group-hover:translate-x-0.5";

/** A section's heading and introduction: the claim and its second half, as one heading. */
export function Intro({ id, title, tail, lead }: { id: string; title: string; tail?: string; lead?: ReactNode }) {
  return (
    <div>
      <h2 id={id} className={H2}>
        {/* Two sentences on one line where they fit, else one under the other. */}
        <span className="inline-block">{unbroken(title)}</span>
        {tail !== undefined && <>{" "}<span className="inline-block">{unbroken(tail)}</span></>}
      </h2>
      {lead !== undefined && <p className={LEAD}>{lead}</p>}
    </div>
  );
}

/**
 * The logo: the mark (brand/README.md: a lime square in a near-black tile, with its edge on the dark
 * theme) at 24px, beside the name set in the page's typeface, as a product's name sits beside its
 * mark in an interface; the brand's lettered lockup stays for the link preview and the brand files.
 */
export function Lockup({ className }: { className?: string }) {
  return (
    <span className={cn("flex items-center gap-2.5", className)}>
      <Mark className="size-6" />
      {/* The lockup's baseline is the name's (where a row aligns it on baselines, as the footer's). */}
      <span className="self-baseline text-wordmark font-semibold text-foreground">Phala Pay</span>
    </span>
  );
}

export function Mark({ className }: { className?: string }) {
  return (
    <svg viewBox="0 0 32 32" aria-hidden="true" className={cn("shrink-0", className)}>
      <rect width="32" height="32" rx="8" className="fill-neutral-950" />
      <path
        fillRule="evenodd"
        d="M8 0H24A8 8 0 0 1 32 8V24A8 8 0 0 1 24 32H8A8 8 0 0 1 0 24V8A8 8 0 0 1 8 0ZM8 1.33A6.67 6.67 0 0 0 1.33 8V24A6.67 6.67 0 0 0 8 30.67H24A6.67 6.67 0 0 0 30.67 24V8A6.67 6.67 0 0 0 24 1.33Z"
        className="hidden fill-white/15 dark:block"
      />
      <rect x="10" y="10" width="12" height="12" rx="3" fill="#cefc5d" />
    </svg>
  );
}

/** The site's one primary action. */
export const GET_STARTED = { href: LINKS.start, label: "Get started" };
export function GetStartedButton() {
  return (
    <Button asChild size="lg" className="group">
      <a href={GET_STARTED.href}>{GET_STARTED.label}<ArrowRight {...ICON} className={NUDGE} /></a>
    </Button>
  );
}

/** Phala Pay's column in a comparison table: a faint lime tint, a highlight rather than a fill. */
export const PHALA_COLUMN = "bg-brand/10 text-foreground";
/** A comparison's table: its narrow cells fill every line, a word alone on the last one or not. */
export const COMPARISON_TABLE = "w-full table-fixed border-collapse text-left [text-wrap-style:auto]";
/** A table's frame. */
export const TABLE_FRAME = "border border-border-strong bg-card";
/** Cells joined in one frame: a line around them and between them, each drawn once. */
export const CELLS = "grid border-t border-l border-border-strong *:border-r *:border-b *:border-border-strong";
/** A cell's padding, wherever a frame has cells: 24px, 32px from lg. */
export const CELL = "p-6 lg:p-8";
/** A cell's text under its title. */
export const CELL_TEXT = "mt-3 text-body-foreground";
/** An introduction, and what stands beside it at the content's right edge from lg, on its last line. */
export const INTRO_ROW = "grid gap-x-12 gap-y-6 lg:grid-cols-[minmax(0,1fr)_auto] lg:items-end";

/** A sequence as numbered cells, each a step's title and what happens in it, or a link to it. */
export function Steps({ items, className }: { items: { title: string; text?: string; href?: string }[]; className: string }) {
  return (
    <ol className={cn(CELLS, CONTENT_GAP, className)}>
      {items.map(({ title, text, href }, index) => {
        const name = <><span className="text-muted-foreground tabular-nums">{index + 1}</span><span>{unbroken(title)}</span></>;
        return (
          <li key={title}>
            {href === undefined ? (
              <div className={CELL}>
                <h3 className={cn(CELL_TITLE, "flex gap-2.5")}>{name}</h3>
                {text !== undefined && <p className={CELL_TEXT}>{unbroken(text)}</p>}
              </div>
            ) : <a href={href} className={cn(CELL, CELL_TITLE, "flex h-full gap-2.5 transition-colors hover:bg-muted focus-visible:-outline-offset-2")}>{name}</a>}
          </li>
        );
      })}
    </ol>
  );
}
