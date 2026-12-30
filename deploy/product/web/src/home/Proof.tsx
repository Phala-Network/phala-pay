import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { CREDIT_TIMES, CUSTOMER } from "../content/site.js";
import { CELLS, CONTAINER } from "../siteParts.js";
import { unbroken } from "../text.js";

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="px-4 py-5 sm:px-6">
      <dt className="text-sm text-muted-foreground">{label}</dt>
      <dd className="mt-1.5 text-base font-medium text-balance">{children}</dd>
    </div>
  );
}

/** Who runs on it, and what it takes: four facts in a hairline grid under the hero. */
export function Proof() {
  return (
    <section aria-label="At a glance">
      <div className={CONTAINER}>
        <dl className={cn(CELLS, "grid-cols-2 lg:grid-cols-[1fr_1fr_1.35fr_1.35fr]")}>
          <Fact label="In production at"><a href={CUSTOMER.href} className="underline-offset-4 hover:underline">{CUSTOMER.name}</a></Fact>
          <Fact label="Fee per payment">0%</Fact>
          <Fact label="Networks">Ethereum, Base, and other EVM networks</Fact>
          <Fact label="Wallet payment to credit">{unbroken(CREDIT_TIMES.map(({ value, network }) => `${value} on ${network}`).join(", "))}</Fact>
        </dl>
      </div>
    </section>
  );
}
