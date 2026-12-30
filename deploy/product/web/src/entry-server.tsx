import type { ReactNode } from "react";
import { renderToString } from "react-dom/server";
import { Header } from "./Header.js";
import { ISLAND_PREFIXES } from "./islands.js";
import { renderHead } from "./Head.js";
import { markdownUrl, pageMetadata, structuredData, type Page } from "./content/head.js";
import { route } from "./content/template.js";
import { ComparePage } from "./ComparePage.js";
import { OnboardAgent } from "./OnboardAgent.js";
import { NotFoundPage } from "./NotFoundPage.js";
import { DocsPage } from "./DocsPage.js";
import { ReferencePage } from "./ReferencePage.js";
import docs from "virtual:docs";
import reference, { modified as referenceModified } from "virtual:reference";
import Demo from "./Demo.js";
import { DemoIsland } from "./DemoIsland.js";
import { SecurityPage } from "./SecurityPage.js";
import { Closing, DeployCommand } from "./home/Closing.js";
import { CodeTabs } from "./home/CodeTabs.js";
import { CompareTeaser } from "./home/CompareTeaser.js";
import { DEMO_ROOT, DemoSection } from "./home/DemoSection.js";
import { Developers } from "./home/Developers.js";
import { Faq } from "./home/Faq.js";
import { Hero } from "./home/Hero.js";
import { CoinSprite } from "./pictures/parts.js";
import { Money } from "./home/Money.js";
import { Proof } from "./home/Proof.js";
import { SiteFooter } from "./SiteFooter.js";
import type { Section } from "./SiteHeader.js";

/**
 * An island: rendered on its own, with the identifier prefix its client root hydrates with, so the
 * ids React generates inside it match.
 */
function Island({ id, prefix, children, className, current, markdown }: { id: string; prefix: string; children: ReactNode; className?: string; current?: Section | null; markdown?: "omit" }) {
  return <div id={id} className={className} data-markdown={markdown} data-current={current ?? undefined} dangerouslySetInnerHTML={{ __html: renderToString(children, { identifierPrefix: prefix }) }} />;
}

/** The "Onboard your agent" button, which src/chrome.tsx hydrates by its id. */
function Onboard({ id }: { id: `onboard-${string}` }) {
  return <Island id={id} prefix={`${id}-`}><OnboardAgent /></Island>;
}

/** The part of the site a page belongs to, for the header. */
function sectionOf(page: Page): Section | null {
  if (page.startsWith("doc:")) return "docs";
  return page === "compare" || page === "reference" || page === "security" ? page : null;
}

function Main({ page }: { page: Page }) {
  const doc = docOf(page);
  if (doc !== undefined) return <DocsPage doc={doc} action={doc.slug === "quickstart" ? <Onboard id="onboard-quickstart" /> : undefined} />;
  switch (page) {
    case "home":
      return (
        <main id="top" className="flex-1">
          <CoinSprite />
          <Hero onboard={<Onboard id="onboard-hero" />} />
          <Proof />
          <Money />
          <Developers code={<Island id="code-tabs" prefix={ISLAND_PREFIXES.code}><CodeTabs /></Island>} />
          <DemoSection island={<Island id="demo-root" prefix={ISLAND_PREFIXES.demo} className={DEMO_ROOT} markdown="omit"><DemoIsland demo={Demo} /></Island>} />
          <CompareTeaser />
          <Faq />
          <Closing onboard={<Onboard id="onboard-closing" />} command={<Island id="deploy-command" prefix={ISLAND_PREFIXES.deployCommand}><DeployCommand /></Island>} />
        </main>
      );
    case "compare":
      return <ComparePage />;
    case "security":
      return <SecurityPage />;
    case "notFound":
      return <NotFoundPage />;
    case "reference":
      return <ReferencePage model={reference} />;
    default:
      throw new Error(`No page ${page}`);
  }
}

/** A doc page's rendered markdown. */
function docOf(page: Page) {
  if (!page.startsWith("doc:")) return undefined;
  const doc = docs.find(({ slug }) => `doc:${slug}` === page);
  if (doc === undefined) throw new Error(`No rendered doc for ${page}`);
  return doc;
}

/** The date a page's content last changed, for the sitemap and the page's structured data. */
export function modified(page: Page): string | null {
  if (page === "reference") return referenceModified;
  return docOf(page)?.modified ?? route(page).lastmod;
}

/** Render only static content: App, browser theme state and demo queries stay client-side. */
export function render(page: Page): { head: string; html: string } {
  const html = renderToString(
    <div className="flex min-h-svh flex-col">
      <a href="#top" className="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-[60] focus:bg-background focus:p-3">Skip to main content</a>
      <Island id="site-header" prefix={ISLAND_PREFIXES.header} className="sticky top-0 z-50" current={sectionOf(page)}><Header current={sectionOf(page)} /></Island>
      <Main page={page} />
      <Island id="site-footer" prefix={ISLAND_PREFIXES.footer}><SiteFooter /></Island>
      {/* Parsed only once the whole page is: a link to its last part scrolls no sooner (src/content/theme-script.ts). */}
      <div id="page-end" hidden />
    </div>,
  );
  const doc = docOf(page);
  return { head: renderHead(pageMetadata(page, doc), structuredData(page, modified(page), doc), markdownUrl(page)), html };
}
