import { COMPARE_DESCRIPTION, COMPARE_KEYWORDS, COMPARE_TITLE } from "./compare.ts";
import { FAQ, HOME_DESCRIPTION, HOME_KEYWORDS, HOME_TITLE, NOT_FOUND_TITLE } from "./site.ts";

import { markdownPath, PAGES, route, type Page } from "./template.ts";
export type { Page } from "./template.ts";
/** A page's head: its canonical URL, or none for a page kept out of search results (the 404 page). */
export interface PageMetadata { title: string; description: string; keywords: string | null; url: string | null }
/** A doc: its heading, from its markdown, and its title and description in search results (./docs.ts). */
export interface DocSummary { title: string; searchTitle: string; description: string }
const origin = "https://pay.phala.com";
const repo = "https://github.com/Phala-Network/phala-pay";
export const SECURITY_TITLE = "Non-custodial crypto payment security | Phala Pay";
export const SECURITY_DESCRIPTION = "Who can move the money in Phala Pay, a non-custodial crypto payments service, what attestation proves, and what happens if the service is compromised.";
export const REFERENCE_TITLE = "Crypto payments API reference | Phala Pay";
export const REFERENCE_DESCRIPTION = "Every endpoint, parameter, and object of the Phala Pay API: quotes, deposit addresses, deposits, refunds, sweeps, treasuries, and webhooks.";

/** The address of a page's markdown, for its `<link rel="alternate">`; none for the 404 page. */
export function markdownUrl(page: Page): string | null {
  const path = markdownPath(page);
  return path === null ? null : `${origin}${path}`;
}

/** A page's head tags. */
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
      return { title: doc.searchTitle, description: doc.description, keywords: null, url: `${origin}${route(page).path ?? ""}` };
  }
}

/**
 * What a page is, for search engines: schema.org types whose parts refer to each other by `@id`,
 * stating only what is true of the page or the software. `modified` is the date its content last
 * changed.
 */
export function structuredData(page: Page, modified: string | null, doc?: DocSummary): Record<string, unknown> {
  const metadata = pageMetadata(page, doc);
  const dateModified = modified === null ? {} : { dateModified: modified };
  const publisher = { "@id": `${origin}/#organization` };
  const isPartOf = { "@id": `${origin}/#website` };
  const organization = {
    "@type": "Organization", ...publisher, name: "Phala Network", url: "https://phala.com",
    logo: "https://phala.com/home/logo.svg", sameAs: ["https://github.com/Phala-Network"],
  };
  const website = {
    "@type": "WebSite", ...isPartOf, name: "Phala Pay", url: `${origin}/`, description: HOME_DESCRIPTION, publisher,
  };
  if (metadata.url === null) return { "@context": "https://schema.org", "@graph": [organization, website] };
  const { url, title: name, description } = metadata;
  const webpage = { "@type": "WebPage", "@id": `${url}#webpage`, url, name, description, ...dateModified, isPartOf, publisher };
  if (page === "home") {
    const software = { "@id": `${origin}/#software` };
    const license = `${repo}/blob/main/LICENSE`;
    return { "@context": "https://schema.org", "@graph": [
      organization, website, { ...webpage, mainEntity: software },
      {
        "@type": "SoftwareApplication", ...software, name: "Phala Pay", url, description, applicationCategory: "FinanceApplication",
        // The service's containers (Dockerfile).
        operatingSystem: "Linux", license, offers: { "@type": "Offer", price: "0", priceCurrency: "USD" }, author: publisher, publisher,
      },
      {
        "@type": "SoftwareSourceCode", "@id": `${origin}/#source`, name: "Phala Pay", codeRepository: repo, license,
        // The service, the browser and Node.js SDKs, and the Python SDK.
        programmingLanguage: ["Rust", "TypeScript", "Python"], targetProduct: software, author: publisher, publisher,
      },
      {
        "@type": "FAQPage", "@id": `${origin}/#faq`, isPartOf,
        mainEntity: FAQ.map(({ question, answer }) => ({ "@type": "Question", name: question, acceptedAnswer: { "@type": "Answer", text: answer } })),
      },
    ] };
  }
  const path = route(page).path ?? "";
  const trail = [{ name: "Phala Pay", path: "/" }];
  if (doc !== undefined || page === "reference") trail.push({ name: "Docs", path: "/docs" });
  if (path !== "/docs") trail.push({ name: doc?.title ?? (page === "reference" ? "API reference" : page === "security" ? "Security" : "Compare"), path });
  const breadcrumb = { "@id": `${url}#breadcrumb` };
  return { "@context": "https://schema.org", "@graph": [
    organization, website, { ...webpage, breadcrumb },
    ...(doc === undefined ? [] : [{
      "@type": "TechArticle", "@id": `${url}#article`, headline: doc.title, description, ...dateModified, author: publisher, publisher,
      mainEntityOfPage: { "@id": `${url}#webpage` },
    }]),
    {
      "@type": "BreadcrumbList", ...breadcrumb,
      itemListElement: trail.map((item, index) => ({ "@type": "ListItem", position: index + 1, name: item.name, item: `${origin}${item.path}` })),
    },
  ] };
}
