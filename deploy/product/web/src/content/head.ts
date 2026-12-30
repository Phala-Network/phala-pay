import sdkPackage from "../../../../../sdk/js/package.json" with { type: "json" };
import { COMPARE_DESCRIPTION, COMPARE_KEYWORDS, COMPARE_TITLE } from "./compare.ts";
import { FAQ, HOME_DESCRIPTION, HOME_KEYWORDS, HOME_TITLE, NOT_FOUND_TITLE } from "./site.ts";

import { markdownPath, PAGES, route, type Page } from "./template.ts";
export type { Page } from "./template.ts";
/** A page's head: its canonical URL, or none for a page kept out of search results (the 404 page). */
export interface PageMetadata { title: string; description: string; keywords: string | null; url: string | null }
/** A doc's own title and summary, from its markdown (its H1 and first paragraph). */
export interface DocSummary { title: string; description: string }
const origin = "https://pay.phala.com";
const repo = "https://github.com/Phala-Network/phala-pay";
export const SECURITY_TITLE = "Security | Phala Pay";
export const SECURITY_DESCRIPTION = "Who can move the money in Phala Pay, what attestation proves, what happens if the service or its operator is compromised.";
export const REFERENCE_TITLE = "API reference | Phala Pay";
export const REFERENCE_DESCRIPTION = "Every endpoint, parameter, and object of the Phala Pay API: quotes, deposit addresses, deposits, refunds, sweeps, treasuries, and webhooks.";

/** The address of a page's markdown, for its `<link rel="alternate">`; none for the 404 page. */
export function markdownUrl(page: Page): string | null {
  const path = markdownPath(page);
  return path === null ? null : `${origin}${path}`;
}

/** A page's head tags; a doc's come from its markdown (`doc`). */
export function pageMetadata(page: Page, doc?: DocSummary): PageMetadata {
  switch (page) {
    case "home":
      return { title: HOME_TITLE, description: HOME_DESCRIPTION, keywords: HOME_KEYWORDS, url: `${origin}${PAGES.home.path}` };
    case "compare":
      return { title: COMPARE_TITLE, description: COMPARE_DESCRIPTION, keywords: COMPARE_KEYWORDS, url: `${origin}${PAGES.compare.path}` };
    case "security":
      return { title: SECURITY_TITLE, description: SECURITY_DESCRIPTION, keywords: null, url: `${origin}${PAGES.security.path}` };
    case "notFound":
      return { title: NOT_FOUND_TITLE, description: HOME_DESCRIPTION, keywords: null, url: null };
    case "reference":
      return { title: REFERENCE_TITLE, description: REFERENCE_DESCRIPTION, keywords: null, url: `${origin}${PAGES.reference.path}` };
    default:
      if (doc === undefined) throw new Error(`No content for ${page}`);
      // A title that already names the product needs no suffix ("Phala Pay documentation").
      return {
        title: doc.title.includes("Phala Pay") ? doc.title : `${doc.title} | Phala Pay docs`,
        description: doc.description, keywords: null, url: `${origin}${route(page).path ?? ""}`,
      };
  }
}

/** The trail to a page: Phala Pay, then the docs, then the page. */
function breadcrumb(id: string, trail: { name: string; path: string }[]) {
  return {
    "@type": "BreadcrumbList", "@id": id,
    itemListElement: trail.map(({ name, path }, index) => ({ "@type": "ListItem", position: index + 1, name, item: `${origin}${path}` })),
  };
}

/** What a page is, for search engines. `modified` is the date its content last changed. */
export function structuredData(page: Page, modified: string | null, doc?: DocSummary): Record<string, unknown> {
  const metadata = pageMetadata(page, doc);
  const home = page === "home";
  const dateModified = modified === null ? {} : { dateModified: modified };
  const organization = {
    "@type": "Organization", "@id": `${origin}/#organization`, name: "Phala Network", url: "https://phala.com",
    logo: "https://phala.com/home/logo.svg", sameAs: ["https://github.com/Phala-Network"],
  };
  const website = {
    "@type": "WebSite", "@id": `${origin}/#website`, name: "Phala Pay", url: `${origin}/`,
    description: HOME_DESCRIPTION, publisher: { "@id": `${origin}/#organization` },
  };
  if (page === "notFound") return { "@context": "https://schema.org", "@graph": [organization, website] };
  if (page === "reference" || page.startsWith("doc:")) {
    const path = route(page).path ?? "";
    const trail = [{ name: "Phala Pay", path: "/" }, { name: "Docs", path: "/docs" }];
    if (path !== "/docs") trail.push({ name: page === "reference" ? "API reference" : doc?.title ?? "", path });
    return { "@context": "https://schema.org", "@graph": [
      organization, website,
      {
        "@type": page === "reference" ? "WebPage" : "TechArticle", "@id": `${origin}${path}#webpage`, url: metadata.url,
        ...(page === "reference" ? { name: metadata.title } : { headline: doc?.title }), description: metadata.description, ...dateModified,
        isPartOf: { "@id": `${origin}/#website` }, publisher: { "@id": `${origin}/#organization` }, breadcrumb: { "@id": `${origin}${path}#breadcrumb` },
      },
      breadcrumb(`${origin}${path}#breadcrumb`, trail),
    ] };
  }
  return { "@context": "https://schema.org", "@graph": home ? [
      organization, website,
      {
        "@type": "SoftwareApplication", name: "Phala Pay", url: `${origin}/`, applicationCategory: "FinanceApplication",
        softwareVersion: sdkPackage.version, license: `${repo}/blob/main/LICENSE`, offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
        publisher: { "@id": `${origin}/#organization` }, description: HOME_DESCRIPTION,
      },
      { "@type": "SoftwareSourceCode", name: "Phala Pay", codeRepository: repo, license: `${repo}/blob/main/LICENSE` },
      { "@type": "FAQPage", mainEntity: FAQ.map(({ question, answer }) => ({ "@type": "Question", name: question, acceptedAnswer: { "@type": "Answer", text: answer } })) },
    ] : [
      organization, website,
      { "@type": "WebPage", "@id": `${metadata.url}#webpage`, url: metadata.url, name: metadata.title, description: metadata.description, ...dateModified, isPartOf: { "@id": `${origin}/#website` }, breadcrumb: { "@id": `${metadata.url}#breadcrumb` } },
      breadcrumb(`${metadata.url}#breadcrumb`, [{ name: "Phala Pay", path: "/" }, { name: page === "security" ? "Security" : "Compare", path: route(page).path ?? "" }]),
    ] };
}
