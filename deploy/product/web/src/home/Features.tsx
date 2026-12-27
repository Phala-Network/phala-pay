import { ArrowRight, Check } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { FEATURES } from "../content/site.js";
import { CONTAINER, ICON, Intro, LINKS, NUDGE, SECTION } from "../siteParts.js";
import { unbroken } from "../text.js";
import { AddressScene } from "../vignettes/AddressScene.js";
import { AttestationScene } from "../vignettes/AttestationScene.js";
import { CheckoutScene } from "../vignettes/CheckoutScene.js";
import { LedgerScene } from "../vignettes/LedgerScene.js";
import { ReversalScene } from "../vignettes/ReversalScene.js";

/**
 * A panel for one feature: what it does and where to read on, over (or beside) the product doing it.
 * From lg, two panels in a row share its two lines (subgrid): their scenes start and end together.
 */
function Feature({ title, text, link, scene, wide = false, className, children }: {
  title: string; text: string; link: { href: string; label: string }; scene: ReactNode; wide?: boolean; className?: string; children?: ReactNode;
}) {
  return (
    <div data-feature className={cn("grid min-w-0 content-between gap-8 sm:gap-10 rounded-2xl border bg-surface p-5 sm:p-8 xl:p-10", wide ? "lg:grid-cols-12 lg:items-center lg:gap-8" : "lg:row-span-2 lg:grid-rows-subgrid", className)}>
      <div className={cn("min-w-0", wide && "lg:col-span-4")}>
        <h3 className="text-title-xs font-semibold text-balance">{title}</h3>
        <p className="mt-3 max-w-measure text-pretty text-body-foreground">{unbroken(text)}</p>
        {children}
        <a href={link.href} className="group mt-4 inline-flex min-h-11 items-center gap-1.5 text-sm font-medium hover:underline hover:underline-offset-4">
          {link.label}<ArrowRight {...ICON} className={cn("size-4", NUDGE)} />
        </a>
      </div>
      <div className={cn("min-w-0", wide ? "lg:col-span-8 lg:col-start-5 xl:col-span-7 xl:col-start-6" : "self-end lg:grid lg:self-stretch")}>{scene}</div>
    </div>
  );
}

export function Features() {
  const { checkout, addresses, ledger, reversals, attestation } = FEATURES;
  return (
    <section aria-labelledby="features-title">
      <div className={cn(CONTAINER, SECTION)}>
        <Intro id="features-title" title={FEATURES.title} tail={FEATURES.tail} />
        <div className="mt-12 grid gap-5 lg:mt-14 lg:grid-cols-12 xl:gap-6">
          <Feature wide className="lg:col-span-12" title={checkout.title} text={checkout.text} link={{ href: `${LINKS.docs}/sdk/react`, label: "React components" }} scene={<CheckoutScene />}>
            <ul className="mt-5 grid gap-2.5 text-sm">
              {checkout.points.map((point) => (
                <li key={point} className="flex items-start gap-2.5"><Check aria-hidden="true" strokeWidth={2.25} className="mt-0.5 size-4 shrink-0 text-brand-ink" />{point}</li>
              ))}
            </ul>
          </Feature>
          <Feature className="lg:col-span-5" {...addresses} link={{ href: `${LINKS.integration}#15-deposit-addresses`, label: "Deposit addresses" }} scene={<AddressScene />} />
          <Feature className="dark bg-background text-foreground lg:col-span-7" {...ledger} link={{ href: `${LINKS.integration}#2-webhooks-and-fulfillment`, label: "Webhooks and fulfillment" }} scene={<LedgerScene />} />
          <Feature className="lg:col-span-7" {...reversals} link={{ href: `${LINKS.integration}#3-refunds`, label: "Refunds" }} scene={<ReversalScene />} />
          <Feature className="lg:col-span-5" {...attestation} link={{ href: "/security#attestation", label: "How attestation works" }} scene={<AttestationScene />} />
        </div>
      </div>
    </section>
  );
}
