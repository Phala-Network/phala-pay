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
 * centred on a wider screen. Inside it, the 12-column grid of src/layout.ts; running text keeps a
 * measure (LEAD, `max-w-measure`).
 */
export const CONTAINER = "mx-auto w-full max-w-[calc(var(--container-page)+2*var(--spacing-gutter))] px-gutter";
/** Every page's H1 but the home page's. */
export const H1 = "font-heading text-title font-normal text-balance sm:text-display-sm";
/** Every H2. */
export const H2 = "font-heading text-title-sm font-normal text-balance sm:text-title";
/** A section's introduction under its heading, at a reading measure, its lines balanced; a step larger from lg. */
export const LEAD = "max-w-measure text-lead text-balance text-body-foreground lg:text-lead-lg";
/** One rhythm for every section, set apart by space alone: 56px above and below on phones, 72px from md, 96px from lg. */
export const SECTION = "py-14 md:py-18 lg:py-24";
/** The one distance from a section introduction to its content. */
export const CONTENT_GAP = "mt-10 lg:mt-12";
/** Shared top offset for the top-level pages. */
export const PAGE_TOP = "pt-14 md:pt-18 lg:pt-24";
/** Shared gap below a page heading before its lead or first content. */
export const PAGE_LEAD_GAP = "mt-5";
export const ICON = { "aria-hidden": true, strokeWidth: 1.75 } as const;
/** An inline text link, in the text's colour. */
export const TEXT_LINK = "font-medium text-foreground underline decoration-foreground/30 underline-offset-4 transition-colors hover:decoration-foreground";
/** An arrow that leads a link or button on, nudged on hover where motion is welcome. */
export const NUDGE = "motion-safe:transition-transform motion-safe:group-hover:translate-x-0.5";

/** A section's heading and introduction: the claim and its second half, as one heading. */
export function Intro({ id, title, tail, lead }: { id: string; title: string; tail?: string; lead?: ReactNode }) {
  return (
    <div className="max-w-3xl">
      <h2 id={id} className={H2}>
        {/* Two sentences on one line where they fit, else one under the other. */}
        <span className="inline-block">{unbroken(title)}</span>
        {tail !== undefined && <>{" "}<span className="inline-block">{unbroken(tail)}</span></>}
      </h2>
      {lead !== undefined && <p className={cn(LEAD, "mt-5")}>{lead}</p>}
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
/** A table's frame. */
export const TABLE_FRAME = "border border-border-strong bg-card";
/** Cells joined in one frame: a line around them and between them, each drawn once. */
export const CELLS = "grid border-t border-l border-border-strong *:border-r *:border-b *:border-border-strong";
