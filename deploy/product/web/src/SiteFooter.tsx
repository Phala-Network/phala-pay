import { cn } from "@/lib/utils";
import { ASIDE, GRID, MAIN } from "./layout.js";
import { TAGLINE } from "./content/site.js";
import { LINKS, CONTAINER, Lockup, ReleaseBadge } from "./siteParts.js";

const FOOTER: { title: string; links: { href: string; label: string }[] }[] = [
  {
    title: "Product",
    links: [
      { href: "/#demo", label: "Demo" },
      { href: LINKS.security, label: "Security" },
      { href: "/compare", label: "Compare" },
      { href: LINKS.overview, label: "How it works" },
      { href: LINKS.selfHosting, label: "Self-hosting" },
    ],
  },
  {
    title: "Developers",
    links: [
      { href: LINKS.docs, label: "Documentation" },
      { href: LINKS.integration, label: "Integration guide" },
      { href: LINKS.reference, label: "API reference" },
      { href: LINKS.changelog, label: "Changelog" },
    ],
  },
  {
    title: "Packages",
    links: [
      { href: "https://www.npmjs.com/package/@phala/pay-react", label: "@phala/pay-react" },
      { href: "https://www.npmjs.com/package/@phala/pay", label: "@phala/pay" },
      { href: "https://www.npmjs.com/package/@phala/pay-server", label: "@phala/pay-server" },
      { href: "https://pypi.org/project/phala-pay/", label: "phala-pay (Python)" },
    ],
  },
  {
    title: "Open source",
    links: [
      { href: LINKS.repo, label: "GitHub" },
      { href: LINKS.license, label: "Apache-2.0 license" },
    ],
  },
];

/** Phala's own pages: the company, its cloud, and the policies that cover its products. */
const PHALA = {
  home: "https://phala.com",
  // Phala Cloud's own overview: the console (cloud.phala.com) sends a visitor who is not signed in
  // to phala.com, which "A Phala product" already links.
  cloud: "https://docs.phala.com/phala-cloud/what-is/what-is-phala-cloud",
  privacy: "https://phala.com/privacy",
  terms: "https://phala.com/terms",
};

const TRUST_LINKS: { href: string; label: string }[] = [
  { href: PHALA.cloud, label: "Phala Cloud" },
  { href: LINKS.policy, label: "Security policy" },
  { href: LINKS.disclosure, label: "Responsible disclosure" },
  { href: PHALA.privacy, label: "Privacy" },
  { href: PHALA.terms, label: "Terms" },
];

/**
 * The brand in the first third (the name, the line, the release's status), the links in the other
 * two: the brand's name and the columns' titles on one baseline.
 */
export function SiteFooter() {
  return (
    <footer className="border-t">
      <div data-layout="aside" className={cn(CONTAINER, GRID, "gap-y-14 pt-20 pb-12 text-sm lg:items-baseline lg:pt-24")}>
        <div data-column="left" className={ASIDE}>
          <Lockup />
          <p className="mt-4 max-w-xs text-pretty text-body-foreground">{TAGLINE}. Open source, self-hosted, on Ethereum, Base, and other EVM networks.</p>
          <ReleaseBadge className="mt-6" />
        </div>
        {/* Four columns of links where they fit (from sm), two by two on a phone, one under another
            on the narrowest, where a package's name would not fit half its width. */}
        <div data-column="right" className={cn(MAIN, "grid gap-x-10 gap-y-12 min-[22.5rem]:grid-cols-2 sm:grid-cols-4")}>
          {FOOTER.map((column) => (
            <nav key={column.title} aria-label={column.title}>
              <p className="mono-label text-muted-foreground">{column.title}</p>
              {/* Rows 44px tall for touch, 32px from md. */}
              <ul className="mt-3">
                {column.links.map(({ href, label }) => (
                  <li key={label}>
                    <a className="inline-flex min-h-11 items-center text-body-foreground transition-colors hover:text-foreground md:min-h-8" href={href}>
                      {label}
                    </a>
                  </li>
                ))}
              </ul>
            </nav>
          ))}
        </div>
        {/* Who makes it, and the policies a payments product is judged by, as Stripe's and Coinbase
            Commerce's footers close: the maker on the left, the legal and security links beside it. */}
        <div className="flex flex-col gap-4 border-t pt-8 text-muted-foreground md:flex-row md:items-center md:justify-between lg:col-span-12">
          <p>
            © 2026 Phala Network ·{" "}
            <a className="inline-flex min-h-11 items-center text-body-foreground transition-colors hover:text-foreground md:min-h-8" href={PHALA.home}>A Phala product</a>
          </p>
          <nav aria-label="Legal and security">
            <ul className="flex flex-wrap gap-x-6">
              {TRUST_LINKS.map(({ href, label }) => (
                <li key={label}>
                  <a className="inline-flex min-h-11 items-center transition-colors hover:text-foreground md:min-h-8" href={href}>{label}</a>
                </li>
              ))}
            </ul>
          </nav>
        </div>
      </div>
    </footer>
  );
}
