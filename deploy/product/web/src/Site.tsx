import { ArrowRight, Check, FileCode2, Landmark, MoveDown, Plus, ShieldCheck, Wallet, type LucideIcon } from "lucide-react";
import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { CARD_INSET } from "@/components/ui/card";
import { CopyButton } from "@/components/ui/copy-button";
import { CodeWindow } from "@/components/code";
import { cn } from "@/lib/utils";
import { ASIDE, GRID, LEFT, MAIN, RIGHT } from "./layout.js";
import { useHydrated } from "./islands.js";
import { ComparisonCell } from "./ComparisonCell.js";
import { Versus } from "./Versus.js";
import { TEASER, TEASER_OTHERS } from "./content/compare.js";
import {
  CLOSING_LEAD, CLOSING_TITLE, CREDIT_TIMES, CUSTODY_LINKS, CUSTODY_NOTE, CUSTODY_PATH, DEMO_LEAD, DEMO_STATUS, DEMO_TITLE,
  DEPLOY_COMMAND, EYEBROWS, FAQ, FEATURES_TITLE, FEE_FIGURE, MONEY_TITLE, PROPERTIES, PROPERTIES_LEAD,
  SDK_PACKAGES, VERIFY_CHECKS, WEBHOOK_EVENTS, type Station,
} from "./content/site.js";
import { divided, unbroken } from "./text.js";
import {
  BAND, CONTAINER, DeployButton, Eyebrow, H2, ICON, Intro, LEAD, LINKS, Mark, NUDGE, PHALA_CELL, PHALA_COLUMN, SECTION, TABLE_FRAME, TEXT_LINK,
} from "./siteParts.js";

/**
 * The demo, directly below the hero, on a band of its own, a section like the others: its label,
 * heading, and introduction, its live status beside them, and the product itself under them. A
 * link to the demo (/#demo) opens at its heading.
 */
export function DemoSection({ island }: { island: ReactNode }) {
  return (
    <section aria-labelledby="demo-title" className="border-b bg-surface">
      <div className={cn(CONTAINER, SECTION)}>
        {/* The introduction, and its status at the row's far end, as the comparison's way on. */}
        <div id="demo" className="flex scroll-mt-24 flex-wrap items-end justify-between gap-x-8 gap-y-6">
          <Intro id="demo-title" eyebrow={EYEBROWS.demo} title={DEMO_TITLE} lead={DEMO_LEAD} />
          <p className="inline-flex h-8 items-center gap-2 rounded-full border bg-card px-3 text-sm font-medium text-body-foreground shadow-card">
            <span aria-hidden="true" className="relative flex size-2">
              <span className="absolute inline-flex size-full rounded-full bg-brand opacity-75 motion-safe:animate-ping" />
              <span className="relative inline-flex size-2 rounded-full bg-brand ring-1 ring-foreground/25" />
            </span>
            {DEMO_STATUS}
          </p>
        </div>
        {/* The demo, prerendered (its island, src/DemoIsland.tsx): both panels are in the page as it
            arrives, so nothing moves when the demo hydrates. Without script it cannot work, so it
            is not shown; a note says why. */}
        <noscript><p className="mt-14 text-sm text-muted-foreground lg:mt-20">The demo needs JavaScript.</p></noscript>
        {island}
      </div>
    </section>
  );
}

/** The demo's island root: under the introduction, as a section's content is, and not shown where script cannot run it. */
export const DEMO_ROOT = "mt-14 noscript:hidden lg:mt-20";

/** The demo's place while its chunk loads. */
export function DemoLoading() {
  return <p role="status" className="text-sm text-muted-foreground">Loading the demo…</p>;
}

const STATION_ICONS: Record<Station, LucideIcon> = { wallet: Wallet, contract: FileCode2, treasury: Landmark };

/**
 * The path a payment takes, as the page's one diagram: three stations, each joined to the next by a
 * rail in the brand's colour with what passes along it; in a row from xl (narrower, the stations'
 * names would wrap), a column below it. A segment runs along each rail, the way the money goes,
 * where motion is welcome. The treasury, the merchant's own, is the destination: marked in the
 * brand's colour.
 */
function CustodyPath() {
  return (
    // The path across the page's width, its stations spread along it.
    <figure>
      <ol className="flex flex-col xl:grid xl:grid-cols-[minmax(0,1fr)_9rem_minmax(0,1fr)_9rem_minmax(0,1fr)] 2xl:grid-cols-[minmax(0,1fr)_11rem_minmax(0,1fr)_11rem_minmax(0,1fr)]">
        {CUSTODY_PATH.map(({ station, role, name, detail }, index) => {
          const Icon = STATION_ICONS[station];
          const last = station === "treasury";
          return (
            <li key={name} className="contents">
              {index > 0 && (
                <span className="flex items-center gap-3 py-2 pl-8 xl:flex-col xl:justify-center xl:gap-2 xl:px-3 xl:py-0">
                  <MoveDown {...ICON} className="size-5 text-brand-ink xl:hidden" />
                  <span className="font-mono text-sm text-muted-foreground">{CUSTODY_LINKS[index - 1]}</span>
                  <span aria-hidden="true" className="hidden w-full items-center text-brand-ink xl:flex">
                    <span className="relative h-px flex-1 overflow-hidden bg-current/40">
                      <span data-rail-segment className="absolute inset-y-0 w-1/3 bg-current motion-safe:animate-rail" />
                    </span>
                    <svg viewBox="0 0 8 10" className="h-2.5 w-2 fill-current"><path d="M0 0L8 5L0 10Z" /></svg>
                  </span>
                </span>
              )}
              <div className={cn("flex flex-col rounded-xl border bg-card p-5 shadow-card min-[24rem]:p-7 sm:p-8 2xl:p-10", last && "border-brand-ink/70 ring-1 ring-brand-ink/30")}>
                <div className="flex items-center justify-between gap-4">
                  <span className={cn("flex size-10 items-center justify-center rounded-lg border bg-muted", last && "border-transparent bg-brand text-brand-foreground")}>
                    <Icon {...ICON} className="size-5" />
                  </span>
                  <span className="mono-label text-muted-foreground">0{index + 1} · {role}</span>
                </div>
                <p className="mt-10 text-heading font-semibold text-balance">{name}</p>
                <p className="mt-3 text-base/7 text-pretty text-body-foreground">{detail}</p>
              </div>
            </li>
          );
        })}
      </ol>
      <figcaption className="mt-12 flex max-w-2xl items-start gap-2.5 text-base text-pretty text-body-foreground xl:items-center">
        <ShieldCheck {...ICON} className="mt-1 size-4 shrink-0 text-brand-ink xl:mt-0" />
        <span>{CUSTODY_NOTE}</span>
      </figcaption>
    </figure>
  );
}

/** Where the money goes, told once, on the band: the claim, and the path under it. */
export function WhereTheMoneyGoes() {
  const [custody] = PROPERTIES;
  return (
    <section aria-labelledby="money-title" className={BAND}>
      <div className={cn(CONTAINER, SECTION)}>
        <Intro id="money-title" eyebrow={EYEBROWS.custody} title={MONEY_TITLE}
          lead={custody === undefined ? undefined : unbroken(custody.text)} />
        <div className="mt-16 lg:mt-20"><CustodyPath /></div>
      </div>
    </section>
  );
}

/**
 * A feature: what it shows (a figure, a meter, a list) in the card's top half, over a rule, and
 * its title and line under it. From lg the card takes two of the grid's rows as a subgrid, so the
 * cards side by side share their rules and their titles' lines.
 */
function FeatureCard({ title, text, className, children }: { title: string; text: string; className?: string; children: ReactNode }) {
  return (
    <div data-feature className={cn("flex min-w-0 flex-col rounded-xl border bg-card shadow-card lg:row-span-2 lg:grid lg:grid-rows-subgrid lg:gap-y-0", className)}>
      <div data-feature-well className={cn("flex flex-col justify-center border-b py-9 sm:py-10 2xl:py-12", CARD_INSET)}>{children}</div>
      <div className={cn("py-8 sm:py-9 2xl:py-10", CARD_INSET)}>
        <h3 className="text-heading font-semibold">{title}</h3>
        <p className="mt-3 max-w-measure text-pretty text-body-foreground lg:text-lg/7">{unbroken(text)}</p>
      </div>
    </div>
  );
}

/** A small label inside a card. */
const CARD_LABEL = "mono-label text-muted-foreground";

/**
 * The time to credit as a meter: one bar per chain on one scale (the slowest is the whole track),
 * one colour, each value printed at its end. Each bar is an SVG rect whose width comes from its
 * seconds: an attribute, not a style (the CSP).
 */
function CreditTimes() {
  const longest = Math.max(...CREDIT_TIMES.rows.map(({ seconds }) => seconds));
  return (
    <figure>
      <figcaption className={cn(CARD_LABEL, "text-pretty")}>{CREDIT_TIMES.caption}</figcaption>
      <dl className="mt-6 grid grid-cols-[5.5rem_minmax(0,1fr)_3.5rem] items-center gap-x-4 gap-y-4 2xl:grid-cols-[6.5rem_minmax(0,1fr)_4rem] 2xl:gap-x-6 2xl:gap-y-5 2xl:text-base">
        {CREDIT_TIMES.rows.map(({ chain, seconds, value }) => (
          <div key={chain} className="contents">
            <dt className="text-sm font-medium 2xl:text-base">{chain}</dt>
            <dd aria-hidden="true">
              <svg className="block h-2 w-full 2xl:h-2.5">
                <rect width="100%" height="100%" rx="4" className="fill-muted" />
                <rect width={`${(seconds / longest) * 100}%`} height="100%" rx="4" className="fill-brand-ink" />
              </svg>
            </dd>
            <dd className="text-right font-mono text-sm tabular-nums 2xl:text-base">{value}</dd>
          </div>
        ))}
      </dl>
      <p className="mt-5 text-sm text-pretty text-muted-foreground 2xl:text-base">{unbroken(CREDIT_TIMES.note)}</p>
    </figure>
  );
}

/**
 * Names as chips, two to a row from sm (none left alone on a row: each list has four), wrapping as
 * they fit on a phone; their label beside them.
 */
function Chips({ label, items }: { label: string; items: string[] }) {
  return (
    <div className="flex flex-col gap-2.5 sm:flex-row sm:items-center">
      <p className={cn(CARD_LABEL, "sm:w-24 sm:shrink-0")}>{label}</p>
      {/* Two columns as wide as their names (a name never breaks inside its chip). */}
      <ul className="flex flex-wrap gap-2.5 sm:grid sm:grid-cols-[repeat(2,max-content)] 2xl:gap-3">
        {items.map((item) => (
          <li key={item} className="inline-flex h-7 items-center justify-self-start rounded-md border bg-muted/50 px-2 font-mono text-mono whitespace-nowrap 2xl:h-8 2xl:px-2.5 2xl:text-sm">{item}</li>
        ))}
      </ul>
    </div>
  );
}

/** What it is for, and four facts as a grid of cards: wide and narrow, then narrow and wide. */
export function Features() {
  const [, fee, speed, verify, api] = PROPERTIES;
  if (fee === undefined || speed === undefined || verify === undefined || api === undefined) return null;
  return (
    <section aria-labelledby="features-title" className="border-b">
      <div className={cn(CONTAINER, SECTION)}>
        <Intro id="features-title" eyebrow={EYEBROWS.features} title={FEATURES_TITLE} lead={PROPERTIES_LEAD} />
        <div className="mt-14 grid gap-6 lg:mt-20 lg:grid-cols-12 lg:gap-8">
          {/* Two rows of two cards, wide and narrow, then narrow and wide. Each card is two of the
              grid's rows (its figure, its text), shared with the card beside it. */}
          <FeatureCard className="lg:col-span-5" title={fee.title} text={fee.text}>
            <p className="text-display-sm font-semibold tabular-nums sm:text-display 2xl:text-display-lg">{FEE_FIGURE.value}</p>
            <p className={cn(CARD_LABEL, "mt-2")}>{FEE_FIGURE.label}</p>
          </FeatureCard>
          <FeatureCard className="lg:col-span-7" title={speed.title} text={speed.text}><CreditTimes /></FeatureCard>
          <FeatureCard className="lg:col-span-7" title={api.title} text={api.text}>
            <div className="flex flex-col gap-5 2xl:gap-6">
              <Chips label="SDKs" items={SDK_PACKAGES} />
              <Chips label="Webhooks" items={WEBHOOK_EVENTS} />
            </div>
          </FeatureCard>
          <FeatureCard className="lg:col-span-5" title={verify.title} text={verify.text}>
            <ul className="flex flex-col gap-3.5 text-sm 2xl:gap-4 2xl:text-base">
              {VERIFY_CHECKS.map((item) => (
                <li key={item} className="flex items-center gap-2.5">
                  <span aria-hidden="true" className="flex size-5 shrink-0 items-center justify-center rounded-full bg-brand text-brand-foreground">
                    <Check strokeWidth={2.5} className="size-3" />
                  </span>
                  {item}
                </li>
              ))}
            </ul>
          </FeatureCard>
        </div>
      </div>
    </section>
  );
}

/** Names in prose: "A, B, and C". */
const list = new Intl.ListFormat("en", { type: "conjunction" });

/**
 * The comparison's summary: from lg a framed table, Phala Pay's column set apart; below lg, Phala Pay
 * beside one provider at a time.
 */
export function CompareTeaser() {
  const [phala, ...others] = TEASER.vendors;
  const more = (
    <Button asChild variant="secondary" className="group">
      <a href="/compare">See the full comparison<ArrowRight {...ICON} className={NUDGE} /></a>
    </Button>
  );
  return (
    // On the surface band: between the features and the questions (both on the page), never beside
    // the lime band, so the two bands meet only once (the demo and the custody path).
    <section aria-labelledby="compare-title" className="border-b bg-surface">
      <div className={cn(CONTAINER, SECTION)}>
        {/* The summary across the grid, the way to the full comparison at its right edge. */}
        <div className="flex flex-wrap items-end justify-between gap-x-8 gap-y-6">
          <Intro id="compare-title" eyebrow={EYEBROWS.compare} title="How Phala Pay compares"
            lead={<>Beside {list.format(others.map(({ name }) => name))}, as each states it. The full comparison adds {list.format(TEASER_OTHERS)}, with a source for every value.</>} />
          <div className="hidden lg:block">{more}</div>
        </div>
        <div className={cn(TABLE_FRAME, "mt-14 hidden lg:mt-16 lg:block")}>
          {/* Four equal columns, on the grid's quarters: the dimension, then each provider. */}
          <table className="w-full table-fixed border-collapse text-left">
            <caption className="sr-only">{list.format(TEASER.vendors.map(({ name }) => name))} on {TEASER.dimensions.length} dimensions.</caption>
            <colgroup>
              <col className="w-1/4" />
              {TEASER.vendors.map(({ id }) => <col key={id} className="w-1/4" />)}
            </colgroup>
            <thead>
              <tr className="border-b bg-surface">
                <td />
                {TEASER.vendors.map(({ id, name }) => (
                  <th key={id} scope="col" className={cn("px-8 py-5 align-bottom text-base font-semibold", id === phala?.id ? PHALA_COLUMN : "text-body-foreground")}>
                    {name}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {TEASER.dimensions.map(({ key, label }) => (
                <tr key={key} className="border-b last:border-b-0">
                  <th scope="row" className="px-8 py-6 align-top text-sm/7 font-medium">{label}</th>
                  {TEASER.vendors.map((vendor) => (
                    <td key={vendor.id} className={cn("px-8 py-6 align-top text-base/7 text-balance", vendor.id === phala?.id ? PHALA_CELL : "text-body-foreground")}>
                      <ComparisonCell cell={vendor[key]} linkSource={false} />
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
        {phala !== undefined && (
          <Versus phala={phala} others={others} dimensions={TEASER.dimensions} linkSource={false} name="teaser-versus" className="mt-12 lg:hidden" />
        )}
        <div className="mt-10 lg:hidden">{more}</div>
      </div>
    </section>
  );
}

/**
 * The questions, each answer folded under it natively (no script, so it works before and without
 * hydration), in two thirds of the grid; their heading in the first third, its first line on the
 * first question's baseline, staying in view beside them from lg.
 */
export function Faq() {
  return (
    <section aria-labelledby="faq-title" className="border-b">
      <div className={cn(CONTAINER, SECTION)}>
        <Eyebrow>{EYEBROWS.faq}</Eyebrow>
        <div data-layout="aside" className={cn(GRID, "mt-4 gap-y-12 lg:items-baseline")}>
          <div data-column="left" className={cn(ASIDE, "lg:sticky lg:top-24")}>
            <h2 id="faq-title" className={H2}>Frequently asked questions</h2>
            <p className={cn(LEAD, "mt-5")}>
              Not answered here? Read the <a className={TEXT_LINK} href={LINKS.docs}>documentation</a> or ask on <a className={TEXT_LINK} href={LINKS.issues}>GitHub</a>.
            </p>
          </div>
          <div data-column="right" className={cn(MAIN, "border-y")}>
            {FAQ.map(({ question, answer }) => (
              <details key={question} className="group border-b last:border-b-0">
                <summary className="flex min-h-18 cursor-pointer list-none items-center justify-between gap-8 py-6 text-base font-medium sm:text-lg 2xl:text-xl [&::-webkit-details-marker]:hidden">
                  <span className="text-balance">{unbroken(question)}</span>
                  <span aria-hidden="true" className="flex size-8 shrink-0 items-center justify-center rounded-full border bg-card text-muted-foreground shadow-card">
                    <Plus strokeWidth={1.75} className="size-4 group-open:rotate-45 motion-safe:transition-transform" />
                  </span>
                </summary>
                <p className="max-w-measure pb-8 text-base/7 text-pretty text-body-foreground sm:pr-14 lg:text-lg/8">{unbroken(answer)}</p>
              </details>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}

/**
 * The close, on the band: the mark, the call to deploy in the brand's colour (its one lime button,
 * dark text on the fill), and beside it from lg (under it on a phone) the one command that does,
 * the two centred on each other across the page's halves.
 */
export function ClosingCta({ command }: { command: ReactNode }) {
  return (
    <section aria-labelledby="closing-title" className={BAND}>
      <div data-layout="split" data-align="center" className={cn(CONTAINER, GRID, "gap-y-14 py-28 lg:items-center lg:py-40 2xl:py-48")}>
        <div data-column="left" className={cn(LEFT, "flex flex-col items-start")}>
          <Mark className="size-12" />
          <h2 id="closing-title" className={cn(H2, "mt-8")}>{CLOSING_TITLE}</h2>
          <p className={cn(LEAD, "mt-6")}>{CLOSING_LEAD}</p>
          <div className="mt-10 flex w-full flex-col gap-3 sm:w-auto sm:flex-row">
            <DeployButton variant="brand" />
            <Button asChild size="lg" variant="secondary"><a href={LINKS.repo}>View on GitHub</a></Button>
          </div>
        </div>
        <div data-column="right" className={RIGHT}>{command}</div>
      </div>
    </section>
  );
}

/**
 * The one-command deploy in a terminal window, an island for its copy button. The command wraps
 * rather than scrolling: every character stays in view on a phone.
 */
export function DeployCommand() {
  const hydrated = useHydrated();
  return (
    <CodeWindow
      // Two lines of a length, so the link never sits alone on a short last line.
      footer={<p className="text-balance">
        Deploys the latest release. To verify the release's provenance first, follow
        the <a className={cn(TEXT_LINK, "whitespace-nowrap text-code-foreground decoration-code-foreground/40 hover:decoration-code-foreground")} href={LINKS.deploy}>high-assurance path</a>.
      </p>}
      header={<>
      <span className="text-sm text-code-muted">Terminal</span>
      {hydrated
        ? <CopyButton value={DEPLOY_COMMAND} label="Copy the deploy command" className="ml-auto text-code-muted hover:bg-white/10 hover:text-code-foreground" />
        : <span aria-hidden="true" className="ml-auto size-8" />}
    </>}>
      {/* Its lines balanced, the URL breaking where it divides where the line is short. */}
      <pre className="px-5 py-4 font-mono text-mono whitespace-pre-wrap text-balance text-code-foreground [overflow-wrap:anywhere]">
        <code><span aria-hidden="true" className="text-code-muted select-none">$ </span>{divided(DEPLOY_COMMAND)}</code>
      </pre>
    </CodeWindow>
  );
}
