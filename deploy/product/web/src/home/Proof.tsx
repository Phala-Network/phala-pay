import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { CREDIT_TIMES, CUSTOMER } from "../content/site.js";
import { CONTAINER } from "../siteParts.js";
import { Coin, type CoinName } from "../vignettes/parts.js";

function Fact({ label, wide = false, children }: { label: string; wide?: boolean; children: ReactNode }) {
  return (
    <div className={cn("flex flex-col gap-3 border-t py-5 sm:pr-6 sm:last:col-span-2 min-[90rem]:col-span-1! min-[90rem]:border-t-0 min-[90rem]:border-l min-[90rem]:py-1 min-[90rem]:pr-2 min-[90rem]:pl-8 min-[90rem]:first:border-l-0 min-[90rem]:first:pl-0", wide && "max-sm:col-span-2")}>
      <dt className="text-sm text-muted-foreground min-[90rem]:whitespace-nowrap">{label}</dt>
      <dd className="flex flex-wrap items-start gap-x-4 gap-y-2 text-base font-medium min-[90rem]:flex-nowrap min-[90rem]:whitespace-nowrap">{children}</dd>
    </div>
  );
}

function Marks({ marks }: { marks: { coin: CoinName; name: string }[] }) {
  return marks.map(({ coin, name }) => <span key={name} className="inline-flex items-center gap-2 whitespace-nowrap"><Coin name={coin} className="size-6" />{name}</span>);
}

/** Who runs on it, and what it takes: one row under the hero. */
export function Proof() {
  return (
    <section aria-label="At a glance" className="min-[90rem]:border-y">
      <div className={CONTAINER}>
        <dl className="grid grid-cols-2 min-[90rem]:grid-cols-[max-content_max-content_max-content_max-content_max-content] min-[90rem]:justify-between min-[90rem]:py-7">
          <Fact label="In production at">
            <a href={CUSTOMER.href} className="text-base font-medium underline-offset-4 hover:underline">{CUSTOMER.name}</a>
          </Fact>
          <Fact label="Fee per payment">0%</Fact>
          <Fact label="Networks" wide><Marks marks={[{ coin: "ethereum", name: "Ethereum" }, { coin: "base", name: "Base" }]} /><span className="font-normal text-muted-foreground min-[90rem]:whitespace-nowrap">+ other EVM</span></Fact>
          <Fact label="Tokens" wide>
            <Marks marks={[{ coin: "usdc", name: "USDC" }, { coin: "usdt", name: "USDT" }, { coin: "pha", name: "PHA" }]} />
            <span className="font-normal text-muted-foreground min-[90rem]:whitespace-nowrap">+ other ERC-20s</span>
          </Fact>
          <Fact label="Wallet payment to credit" wide>
            {CREDIT_TIMES.map(({ value, network }) => <span key={network} className="whitespace-nowrap">{value} <span className="font-normal text-muted-foreground">on {network}</span></span>)}
          </Fact>
        </dl>
      </div>
    </section>
  );
}
