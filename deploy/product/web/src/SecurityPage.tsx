import { Check, ShieldAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { ATTESTATION, PARTIES, POWERS, SCENARIOS, SECURITY, STATUS } from "./content/security.js";
import { ASIDE, GRID, LEFT, MAIN, RIGHT } from "./layout.js";
import { CONTAINER, DARK_SECTION, H1, H2, ICON, Intro, LEAD, LINKS, SECTION, TABLE_FRAME, TEXT_LINK } from "./siteParts.js";
import { unbroken } from "./text.js";
import { AttestationScene } from "./vignettes/AttestationScene.js";

/** The product's status, first and plain. */
function Status() {
  return (
    <div id="status" className="scroll-mt-24 rounded-2xl border border-border-strong bg-surface p-6 sm:p-8">
      <h2 className="flex items-center gap-3 text-heading font-semibold"><ShieldAlert {...ICON} className="size-5 shrink-0 text-warning" /><span>{unbroken(STATUS.title)}</span></h2>
      <p className="mt-3 max-w-measure text-body-foreground">{unbroken(STATUS.text)}</p>
      <ul className="mt-5 grid gap-2.5 border-t pt-5 text-sm">
        {STATUS.done.map((item) => <li key={item} className="flex gap-2.5"><Check aria-hidden="true" strokeWidth={2.25} className="mt-0.5 size-4 shrink-0 text-brand-ink" /><span>{unbroken(item)}</span></li>)}
      </ul>
    </div>
  );
}

/** Each party's column: a slot, lime where the party can. Below lg the answer alone says who. */
function Powers() {
  return (
    <div className={TABLE_FRAME}>
      <table className="w-full border-collapse text-left">
        <caption className="sr-only">What each party can do.</caption>
        <thead className="max-lg:sr-only">
          <tr className="border-b bg-surface text-sm">
            <th scope="col" className="px-6 py-4 font-medium text-muted-foreground 2xl:px-8">Who can</th>
            {PARTIES.map(({ id, name }) => <th key={id} scope="col" className="w-24 px-2 py-4 text-center font-medium whitespace-nowrap">{name}</th>)}
            <th scope="col" className="w-[30%] px-6 py-4 font-medium text-muted-foreground 2xl:px-8">In short</th>
          </tr>
        </thead>
        <tbody>
          {POWERS.map(({ action, who, answer }) => (
            <tr key={action} className="border-b last:border-b-0 max-lg:block max-lg:px-5 max-lg:py-5">
              <th scope="row" className="font-medium text-balance max-lg:block lg:px-6 lg:py-5 2xl:px-8">{action}</th>
              {PARTIES.map(({ id }) => {
                const can = who.includes(id);
                return (
                  <td key={id} className="px-2 text-center max-lg:hidden">
                    <span aria-hidden="true" className={cn("mx-auto flex size-7 items-center justify-center rounded-[25%]", can ? "bg-brand text-brand-foreground ring-1 ring-foreground/20" : "bg-foreground/6")}>{can && <Check strokeWidth={2.75} className="size-4" />}</span>
                    <span className="sr-only">{can ? "Yes" : "No"}</span>
                  </td>
                );
              })}
              <td className="text-sm text-pretty text-body-foreground max-lg:mt-1.5 max-lg:block lg:px-6 lg:py-5 2xl:px-8">{unbroken(answer)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Outcome({ label, children, className }: { label: string; children: string; className?: string }) {
  return (
    <div className={cn("border-t pt-4", className)}>
      <dt className="text-sm font-medium text-muted-foreground">{label}</dt>
      <dd className="mt-1.5 text-pretty text-body-foreground">{unbroken(children)}</dd>
    </div>
  );
}

export function SecurityPage() {
  return (
    <main id="top" className="flex-1">
      <section aria-labelledby="security-title">
        <div data-layout="split" data-align="center" className={cn(CONTAINER, GRID, "gap-y-12 pt-14 pb-20 sm:pt-20 lg:items-center lg:pb-28")}>
          <div data-column="left" className={LEFT}>
            <h1 id="security-title" className={H1}>{SECURITY.title} <span className="block text-muted-foreground">{SECURITY.tail}</span></h1>
            <p className={cn(LEAD, "mt-6")}>{unbroken(SECURITY.lead)}</p>
          </div>
          <div data-column="right" className={RIGHT}><Status /></div>
          <div className="lg:col-span-12 lg:mt-6"><Powers /></div>
        </div>
      </section>

      <section id="attestation" aria-labelledby="attestation-title" className={DARK_SECTION}>
        <div className={cn(CONTAINER, SECTION)}>
          <Intro id="attestation-title" title={ATTESTATION.title} tail={ATTESTATION.tail} lead={ATTESTATION.lead} />
          <div data-layout="split" data-align="center" className={cn(GRID, "mt-12 gap-y-12 lg:mt-16 lg:items-center")}>
            <ol data-column="left" className={cn(LEFT, "grid gap-x-10 gap-y-8 sm:grid-cols-2")}>
              {ATTESTATION.steps.map(({ title, text }, index) => (
                <li key={title} className="border-t pt-5">
                  <h3 className="flex items-start gap-3 font-semibold">
                    <span aria-hidden="true" className="flex size-6 shrink-0 items-center justify-center rounded-[25%] bg-brand text-sm text-brand-foreground">{index + 1}</span>{title}
                  </h3>
                  <p className="mt-2.5 text-body-foreground">{unbroken(text)}</p>
                </li>
              ))}
            </ol>
            <div data-column="right" className={RIGHT}><AttestationScene /></div>
          </div>
          {/* Under the steps, to their column's width. */}
          <div className={cn(GRID, "mt-12")}><p className={cn(LEFT, "text-body-foreground")}>
            {ATTESTATION.limit} The commands are in the <a className={TEXT_LINK} href={`${LINKS.integration}#53-pin-your-accounts-webhook-keys`}>integration guide</a> for merchants and the <a className={cn(TEXT_LINK, "whitespace-nowrap")} href={`${LINKS.selfHosting}#5-verify-the-attestation`}>self-hosting guide</a> for operators.
          </p></div>
        </div>
      </section>

      <section aria-labelledby="scenarios-title">
        <div className={cn(CONTAINER, SECTION)}>
          <Intro id="scenarios-title" title="When something goes wrong." tail="What an attacker gets, and what they don't." />
          <div className="mt-12 grid gap-5 lg:mt-14">
            {SCENARIOS.map(({ title, can, cannot, stops }) => (
              <article key={title} className={cn(GRID, "gap-y-6 rounded-2xl border bg-surface p-5 sm:p-8")}>
                <h3 className="text-heading font-semibold text-balance lg:col-span-3">{title}</h3>
                <dl className="grid gap-6 lg:col-span-9 lg:grid-cols-3 lg:gap-8">
                  <Outcome label="They could">{can}</Outcome>
                  <Outcome label="They could not">{cannot}</Outcome>
                  <Outcome label="What limits it" className="border-t-brand-ink">{stops}</Outcome>
                </dl>
              </article>
            ))}
          </div>
        </div>
      </section>

      <section aria-labelledby="report-title" className="border-t bg-surface">
        <div data-layout="aside" className={cn(CONTAINER, GRID, "gap-y-6 py-16 lg:items-baseline lg:py-20")}>
          <h2 data-column="left" id="report-title" className={cn(H2, ASIDE)}>Found a problem?</h2>
          <div data-column="right" className={MAIN}>
            <p className={LEAD}>Report it privately on GitHub, not in a public issue. The security policy says how, and which versions get fixes.</p>
            <div className="mt-8 flex flex-col gap-3 sm:flex-row">
              <Button asChild size="lg"><a href={LINKS.disclosure}>Report a vulnerability</a></Button>
              <Button asChild size="lg" variant="secondary"><a href={LINKS.policy}>Read the security policy</a></Button>
            </div>
          </div>
        </div>
      </section>
    </main>
  );
}
