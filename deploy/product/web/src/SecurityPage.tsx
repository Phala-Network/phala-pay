import { Check } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { ATTESTATION, PARTIES, POWERS, SCENARIOS, SECURITY, STATUS } from "./content/security.js";
import { ASIDE, GRID, MAIN } from "./layout.js";
import { CELL, CELL_TITLE, CELLS, CONTAINER, CONTENT_GAP, H1, H2, Intro, LEAD, LINKS, SECTION, Steps, TABLE_FRAME, TEXT_LINK } from "./siteParts.js";
import { unbroken } from "./text.js";

/** Each party's column: a tick where the party can. Below lg, who can is a line under the action. */
function Powers() {
  return (
    <div className={TABLE_FRAME}>
      <table className="w-full border-collapse text-left">
        <caption className="sr-only">What each party can do.</caption>
        <thead className="max-lg:sr-only">
          <tr className="border-b text-sm">
            <th scope="col" className="px-6 py-6 font-medium text-muted-foreground xl:px-8">Who can</th>
            {PARTIES.map(({ id, name }) => <th key={id} scope="col" className="w-20 px-2 py-6 xl:w-24 text-center font-medium whitespace-nowrap">{name}</th>)}
            <th scope="col" className="w-[30%] px-6 py-6 font-medium text-muted-foreground xl:px-8">In short</th>
          </tr>
        </thead>
        <tbody>
          {POWERS.map(({ action, who, answer }) => (
            <tr key={action} className="border-b last:border-b-0 max-lg:block max-lg:p-6">
              <th scope="row" className={cn(CELL_TITLE, "max-lg:block lg:px-6 lg:py-8 xl:px-8")}>{action}</th>
              {/* No one: the answer alone says it. */}
              <td data-markdown="omit" className={cn("mt-3 block text-sm font-medium lg:hidden", who.length === 0 && "hidden")}>
                <span className="flex flex-wrap gap-x-4 gap-y-1">
                  {PARTIES.filter(({ id }) => who.includes(id)).map(({ id, name }) => (
                    <span key={id} className="inline-flex items-center gap-1.5"><Check aria-hidden="true" strokeWidth={2.25} className="size-4 text-brand-ink" />{name}</span>
                  ))}
                </span>
              </td>
              {PARTIES.map(({ id }) => {
                const can = who.includes(id);
                return (
                  <td key={id} className="px-2 text-center max-lg:hidden">
                    {can ? <Check aria-hidden="true" strokeWidth={2.25} className="mx-auto size-5 text-brand-ink" /> : <span aria-hidden="true" className="text-muted-foreground">–</span>}
                    <span className="sr-only">{can ? "Yes" : "No"}</span>
                  </td>
                );
              })}
              <td className="text-sm text-body-foreground max-lg:mt-3 max-lg:block lg:px-6 lg:py-8 xl:px-8">{unbroken(answer)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Outcome({ label, children }: { label: string; children: string }) {
  return (
    <div>
      <dt className="text-sm font-medium text-muted-foreground">{label}</dt>
      <dd className="mt-2 text-body-foreground">{unbroken(children)}</dd>
    </div>
  );
}

export function SecurityPage() {
  return (
    <main id="top" className="flex-1">
      <section aria-labelledby="security-title">
        <div className={cn(CONTAINER, SECTION)}>
          <h1 id="security-title" className={H1}><span className="inline-block">{SECURITY.title}</span>{" "}<span className="inline-block">{SECURITY.tail}</span></h1>
          <p className={LEAD}>{unbroken(SECURITY.lead)}</p>
          <div className={CONTENT_GAP}><Powers /></div>
        </div>
      </section>

      <section id="attestation" aria-labelledby="attestation-title">
        <div className={cn(CONTAINER, SECTION)}>
          <Intro id="attestation-title" title={ATTESTATION.title} tail={ATTESTATION.tail} lead={ATTESTATION.lead} />
          <Steps items={ATTESTATION.steps} className="sm:grid-cols-2 xl:grid-cols-4" />
          <p className="mt-12 text-body-foreground">
            {ATTESTATION.limit} The commands are in the <a className={TEXT_LINK} href={`${LINKS.integration}#53-pin-your-accounts-webhook-keys`}>integration guide</a> for merchants and the <a className={TEXT_LINK} href={`${LINKS.selfHosting}#5-verify-the-attestation`}>self-hosting guide</a> for operators.
          </p>
        </div>
      </section>

      <section aria-labelledby="scenarios-title">
        <div className={cn(CONTAINER, SECTION)}>
          <Intro id="scenarios-title" title="When something goes wrong." tail="What an attacker gets, and what they don’t." />
          <div className={cn(CELLS, CONTENT_GAP)}>
            {SCENARIOS.map(({ title, can, cannot, stops }) => (
              <article key={title} className={cn(GRID, CELL, "gap-y-6")}>
                <h3 className={cn(CELL_TITLE, "lg:col-span-3")}>{title}</h3>
                <dl className="grid gap-6 lg:col-span-9 xl:grid-cols-3 xl:gap-8">
                  <Outcome label="They could">{can}</Outcome>
                  <Outcome label="They could not">{cannot}</Outcome>
                  <Outcome label="What limits it">{stops}</Outcome>
                </dl>
              </article>
            ))}
          </div>
        </div>
      </section>

      <section aria-labelledby="report-title">
        <div data-layout="aside" className={cn(CONTAINER, GRID, SECTION, "lg:items-baseline")}>
          <h2 data-column="left" id="report-title" className={cn(H2, ASIDE)}>Found a problem?</h2>
          <div data-column="right" className={MAIN}>
            <p className={cn(LEAD, "lg:mt-0")}>Report it privately on GitHub, not in a public issue. The security policy says how, and which versions get fixes.</p>
            <div className="mt-8 flex flex-wrap gap-3">
              <Button asChild size="lg"><a href={LINKS.disclosure}>Report a vulnerability</a></Button>
              <Button asChild size="lg" variant="secondary"><a href={LINKS.policy}>Read the security policy</a></Button>
            </div>
          </div>
          {/* How releases work, and what checks them: a row at the page's end. */}
          <div id="status" className={cn(GRID, "mt-section scroll-mt-24 gap-y-3 border-t pt-12 lg:col-span-12 lg:items-baseline")}>
            <h2 className={cn(CELL_TITLE, ASIDE)}>{STATUS.title}</h2>
            <div className={MAIN}>
              <p className="text-body-foreground">{unbroken(STATUS.text)}</p>
              <ul className="mt-6 flex flex-wrap gap-x-6 gap-y-2 text-sm">
                {STATUS.done.map((item) => <li key={item} className="flex items-center gap-2"><Check aria-hidden="true" strokeWidth={2.25} className="size-4 shrink-0 text-brand-ink" /><span>{unbroken(item)}</span></li>)}
              </ul>
            </div>
          </div>
        </div>
      </section>
    </main>
  );
}
