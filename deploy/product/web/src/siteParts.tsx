// What the site's sections, header, footer, and pages share: links, widths, type, and the brand.
import { ArrowRight, ChevronRight } from "lucide-react";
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
  // The guide's one-command deploy to your own Phala Cloud workspace, beside its other two paths.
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
 * viewport less a gutter on each side (`--spacing-gutter`: 24px on a phone, 32px at 1280, 40px at
 * 1440), up to 1600px (`--container-page`), centred on a wider screen. A section's background and
 * its rules stay on the section, from one edge of the viewport to the other; only its content is
 * held. Inside it, the 12-column grid of src/layout.ts; running text keeps a measure (LEAD,
 * `max-w-measure`).
 */
export const CONTAINER = "mx-auto w-full max-w-[calc(var(--container-page)+2*var(--spacing-gutter))] px-gutter";
/** Every page's H1 but the home page's. */
export const H1 = "text-title font-semibold text-balance sm:text-display-sm 2xl:text-display";
/** Every H2: a step larger on a wide screen. */
export const H2 = "text-title-sm font-semibold text-balance sm:text-title 2xl:text-title-lg";
/** A section's introduction under its heading, at a reading measure, its lines balanced; a step larger from lg. */
export const LEAD = "max-w-measure text-lead text-balance text-body-foreground lg:text-lead-lg";
/** One rhythm for every section: 64px above and below on phones, 112px from lg, 128px from 2xl. */
export const SECTION = "py-16 sm:py-20 lg:py-28 2xl:py-32";
/** The one distance from a section introduction to its content. */
export const CONTENT_GAP = "mt-12 lg:mt-14";
/** Shared top offset for the top-level pages. */
export const PAGE_TOP = "pt-16 sm:pt-20 lg:pt-24 2xl:pt-28";
/** Shared gap below a page heading before its lead or first content. */
export const PAGE_LEAD_GAP = "mt-5";
/**
 * A section in the dark theme whatever the page's: where the money goes, and the close. On the dark
 * page, its rules set it apart.
 */
export const DARK_SECTION = "dark border-y bg-background text-foreground";
export const ICON = { "aria-hidden": true, strokeWidth: 1.75 } as const;
/** An inline text link, in the text's colour. */
export const TEXT_LINK = "font-medium text-foreground underline decoration-foreground/30 underline-offset-4 transition-colors hover:decoration-foreground";
/** An arrow that leads a link or button on, nudged on hover where motion is welcome. */
export const NUDGE = "motion-safe:transition-transform motion-safe:group-hover:translate-x-0.5";

/**
 * The label above a heading: Geist Mono, uppercase, after a small square in the brand's colour (the
 * mark's inner square).
 */
export function Eyebrow({ children, className }: { children: ReactNode; className?: string }) {
  return (
    // In the line, not a flex row: the label's baseline is its text's, as the grid's alignment reads it.
    <p className={cn("mono-label text-muted-foreground", className)}>
      <span aria-hidden="true" className="mr-2 inline-block size-1.5 bg-brand-ink align-middle" />
      {children}
    </p>
  );
}

/**
 * A section's heading and introduction: the claim, and its second half in the muted colour, as one
 * heading.
 */
export function Intro({ id, title, tail, lead }: { id: string; title: string; tail?: string; lead?: ReactNode }) {
  return (
    <div className="max-w-3xl">
      <h2 id={id} className={H2}>
        {unbroken(title)}
        {tail !== undefined && <>{" "}<span className="block text-balance text-muted-foreground">{unbroken(tail)}</span></>}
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
      <rect x="10" y="10" width="12" height="12" rx="3" className="fill-brand" />
    </svg>
  );
}

/** The arrowed primary action: deploying a testnet instance. */
export function DeployButton({ variant = "primary" }: { variant?: "primary" | "brand" }) {
  return (
    <Button asChild size="lg" variant={variant} className="group">
      <a href={LINKS.deploy}>Start a testnet instance<ArrowRight {...ICON} className={NUDGE} /></a>
    </Button>
  );
}

/**
 * The release's status, a neutral badge (a status, not the brand's accent) in the hero and the
 * footer, linked to the security page's account of it.
 */
export function ReleaseBadge({ className }: { className?: string }) {
  return (
    <a href={`${LINKS.security}#status`} className={cn("group inline-flex min-h-8 items-center gap-2.5 rounded-full border bg-card px-3 text-sm text-body-foreground shadow-card transition-colors hover:text-foreground", className)}>
      <span className="mono-label text-foreground">Pre-1.0</span>
      <ChevronRight {...ICON} className={cn("size-4 text-muted-foreground", NUDGE)} />
    </a>
  );
}

/**
 * Phala Pay's column in a comparison table: a rule in the brand's colour above its heading and a
 * faint lime tint down it, a highlight rather than a fill, in either theme. Its text stays in the
 * foreground colour.
 */
export const PHALA_COLUMN = "border-t-2 border-t-brand-ink bg-brand/10 text-foreground";
/** A cell of Phala Pay's column. */
export const PHALA_CELL = "bg-brand/10 text-foreground";
/** A comparison table in its frame: the window's radius, the card's edge and shadow. */
export const TABLE_FRAME = "overflow-hidden rounded-xl border bg-card shadow-card";
