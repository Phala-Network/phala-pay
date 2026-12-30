import { ArrowLeft, ArrowRight, ChevronDown } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { DOC_SECTIONS, DOCS, docPath, type DocEntry } from "./content/docs.js";
import type { RenderedDoc, TocEntry } from "../scripts/markdown.ts";
import { CONTAINER, PAGE_TOP, REPO } from "./siteParts.js";
import { divided, unbroken } from "./text.js";

/**
 * The docs' and the reference's layout, across the page's width: the navigation in a column of its
 * own width (wider on a wider screen, the same on every docs and reference page, so moving between
 * them moves nothing), the one part of the site that may stick and scroll on its own; the page in
 * the rest, its text at a reading measure. Both start their first line on one baseline: the
 * navigation's first label and the page's kicker share a style (LABEL).
 */
export const SIDEBAR_LAYOUT = cn(CONTAINER, "grid flex-1 lg:grid-cols-[15rem_minmax(0,1fr)] lg:gap-x-10 xl:grid-cols-[16rem_minmax(0,1fr)] xl:gap-x-12");
export const NAV_COLUMN = "hidden lg:block";
/** Its text starts on the page's left edge; the current page's mark stands in the gutter. */
export const NAV_SCROLL = "sticky top-18 -ml-2.5 max-h-[calc(100svh-4.5rem)] overflow-y-auto pt-24 pb-12 pr-2";
export const PAGE_COLUMN = cn("min-w-0 pb-28", PAGE_TOP);
/** A small label over a list or a title. */
export const LABEL = "text-sm text-muted-foreground";
/**
 * A link in a sidebar: the current page marked by the brand's rule at its edge, on the muted fill;
 * the section in view (src/scroll-spy.ts, `aria-current="location"`) by the rule alone.
 */
export const NAV_LINK = "flex min-h-11 items-center border-l-2 border-transparent px-2 py-1 text-balance text-body-foreground transition-colors hover:bg-muted hover:text-foreground aria-[current=page]:border-brand-ink aria-[current=page]:bg-muted aria-[current=page]:font-medium aria-[current=page]:text-foreground aria-[current=location]:border-brand-ink aria-[current=location]:text-foreground lg:min-h-8";
/** A link in a page's outline: the section in view (src/scroll-spy.ts) marked by the rule beside it. */
const OUTLINE_LINK = "-ml-px flex items-center border-l border-transparent py-1 text-balance text-muted-foreground transition-colors hover:border-foreground hover:text-foreground aria-[current=location]:border-brand-ink aria-[current=location]:font-medium aria-[current=location]:text-foreground";

/**
 * Rendered markdown, in the site's type: the `docs-prose` rules in src/index.css set its headings,
 * lists, tables, and code blocks on the design system's scale and colours.
 */
export const PROSE = "docs-prose";

/** A doc as the build renders it (scripts/content-plugin.ts): its slug, its file, and its content. */
export interface DocContent extends RenderedDoc { slug: string; file: string }

/**
 * The docs' navigation: each section's pages, the current one marked, with its sections under it
 * (its H2s), so the page's outline is in the one column that may scroll on its own.
 */
function DocsNav({ current, toc = [] }: { current: string | null; toc?: TocEntry[] }) {
  return (
    <nav aria-label="Documentation" className="text-sm">
      {DOC_SECTIONS.map(({ title, pages }) => (
        <div key={title} className="mb-8 last:mb-0">
          <p className={cn(LABEL, "pr-2 pb-1.5 pl-2.5")}>{title}</p>
          <ul>
            {pages.map(({ slug, label }) => (
              <li key={slug}>
                <a href={docPath(slug)} aria-current={slug === current ? "page" : undefined} className={NAV_LINK}>
                  <span>{unbroken(label)}</span>
                </a>
                {slug === current && toc.some(({ depth }) => depth === 2) && (
                  <ul aria-label="On this page" data-scroll-spy className="my-1 ml-2 border-l xl:hidden">
                    {toc.filter(({ depth }) => depth === 2).map(({ id, text }) => (
                      <li key={id}>
                        <a href={`#${id}`} className={cn(OUTLINE_LINK, "min-h-11 pr-2 pl-3 lg:min-h-7")}>
                          <span>{unbroken(text)}</span>
                        </a>
                      </li>
                    ))}
                  </ul>
                )}
              </li>
            ))}
          </ul>
        </div>
      ))}
      <div className="border-t pt-4">
        <a href="/reference" aria-current={current === null ? "page" : undefined} className={cn(NAV_LINK, "font-medium")}>
          API reference
        </a>
      </div>
    </nav>
  );
}

/**
 * Below lg, a page's navigation folds into one row at its top: native, so it works without script.
 * Opened, it pushes the page down; nothing scrolls inside it.
 */
export function DocsMobileNav({ label, children }: { label: string; children: ReactNode }) {
  return (
    <details className="group mb-8 border bg-card lg:hidden">
      <summary className="flex min-h-12 cursor-pointer list-none items-center justify-between px-4 text-sm font-medium [&::-webkit-details-marker]:hidden">
        {label}
        <ChevronDown aria-hidden="true" strokeWidth={1.75} className="size-4 text-muted-foreground group-open:rotate-180 motion-safe:transition-transform" />
      </summary>
      <div className="border-t px-2 py-3">{children}</div>
    </details>
  );
}

function Neighbour({ entry, direction }: { entry: DocEntry | undefined; direction: "previous" | "next" }) {
  if (entry === undefined) return <span />;
  return (
    <a href={docPath(entry.slug)} rel={direction === "previous" ? "prev" : "next"}
      className={cn("group flex flex-col gap-1.5 border border-border-strong px-6 py-5 transition-colors hover:border-foreground", direction === "next" && "items-end text-right")}>
      <span className={cn(LABEL, "flex items-center gap-1.5")}>
        {direction === "previous" && <ArrowLeft aria-hidden="true" className="size-3.5" />}
        {direction === "previous" ? "Previous" : "Next"}
        {direction === "next" && <ArrowRight aria-hidden="true" className="size-3.5" />}
      </span>
      <span className="font-medium">{entry.label}</span>
    </a>
  );
}

/**
 * From xl, the page's sections beside its text at the page's right edge, staying in view; below xl
 * they are under the page's entry in the navigation. A long outline scrolls on its own, as the
 * navigation does. Its column is the grid's from the first paint, so it moves nothing as it arrives
 * after a long text.
 */
function Outline({ toc }: { toc: TocEntry[] }) {
  const sections = toc.filter(({ depth }) => depth === 2);
  if (sections.length === 0) return null;
  return (
    <aside aria-label="Page outline" className="hidden xl:col-start-2 xl:row-start-1 xl:block">
      <div className="sticky top-18 max-h-[calc(100svh-4.5rem)] overflow-y-auto pb-10">
        <nav aria-label="On this page" className="text-sm">
          <p className={cn(LABEL, "pb-2")}>On this page</p>
          <ul data-scroll-spy className="border-l">
            {sections.map(({ id, text }) => (
              <li key={id}>
                <a href={`#${id}`} className={cn(OUTLINE_LINK, "min-h-7 pl-3")}>
                  <span>{unbroken(text)}</span>
                </a>
              </li>
            ))}
          </ul>
        </nav>
      </div>
    </aside>
  );
}

/** A doc; `action` stands under its title. */
export function DocsPage({ doc, action }: { doc: DocContent; action?: ReactNode }) {
  const index = DOCS.findIndex(({ slug }) => slug === doc.slug);
  const section = DOC_SECTIONS.find(({ pages }) => pages.some(({ slug }) => slug === doc.slug));
  return (
    <div data-layout="sidebar" className={SIDEBAR_LAYOUT}>
      {/* The one part of the site that scrolls on its own: the docs' navigation, beside the page. */}
      <aside aria-label="Documentation sidebar" data-column="left" className={NAV_COLUMN}>
        <div className={NAV_SCROLL}>
          <DocsNav current={doc.slug} toc={doc.toc} />
        </div>
      </aside>
      <main id="top" data-column="right" className={PAGE_COLUMN}>
        <DocsMobileNav label="Documentation menu"><DocsNav current={doc.slug} toc={doc.toc} /></DocsMobileNav>
        {/* From xl, the text and its outline: the text beside the navigation, its paragraphs, rules,
            code, and tables all to one width of up to 48rem; the outline a column of its own width at
            the page's right edge. */}
        <div className="xl:grid xl:grid-cols-[minmax(0,1fr)_14rem] xl:gap-x-12">
          <article className="w-full max-w-3xl min-w-0 [--container-measure:none] xl:col-start-1 xl:row-start-1">
            {section !== undefined && <p className={LABEL}>{section.title}</p>}
            {/* A package's name (`@phala/pay-server`) breaks where it divides, on a phone. */}
            <h1 className="mt-3 text-title-sm font-medium text-balance sm:text-title">{doc.title.includes(" ") ? unbroken(doc.title) : divided(doc.title)}</h1>
            {action !== undefined && <div className="mt-6">{action}</div>}
            <div className={cn(PROSE, "mt-8")} dangerouslySetInnerHTML={{ __html: doc.html }} />
            <footer className="mt-20 border-t pt-10">
              <div className="grid gap-4 sm:grid-cols-2">
                <Neighbour entry={DOCS[index - 1]} direction="previous" />
                <Neighbour entry={DOCS[index + 1]} direction="next" />
              </div>
              <p className="mt-8 text-sm text-muted-foreground">
                This page is <a className="font-medium text-foreground underline decoration-foreground/30 underline-offset-4 hover:decoration-foreground" href={`${REPO}/blob/main/${doc.file}`}>{doc.file}</a> in the repository, rendered at build time.
              </p>
            </footer>
          </article>
          <Outline toc={doc.toc} />
        </div>
      </main>
    </div>
  );
}
