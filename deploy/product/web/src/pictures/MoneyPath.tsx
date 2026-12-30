import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import { Coin, Short, TreasuryMark, type CoinName } from "./parts.js";

const LABEL = "Three customers pay: Alice 25 USDC, Bob 100 USDT, and Carol 800 PHA. Each pays a deposit address of their own, "
  + "and every deposit address leads to one place: your treasury, a wallet or Safe you control.";

const PAYMENTS: { customer: string; amount: string; coin: CoinName; address: string }[] = [
  { customer: "Alice", amount: "25 USDC", coin: "usdc", address: "0x7A3f…c21E" },
  { customer: "Bob", amount: "100 USDT", coin: "usdt", address: "0x19bC…04Fd" },
  { customer: "Carol", amount: "800 PHA", coin: "pha", address: "0xE5d0…77a9" },
];

/** A stage of the path: its name over its rows, joined in one frame. */
function Stage({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <p className="mb-2.5 text-sm font-medium lg:h-5">{name}</p>
      <div className="divide-y border border-border-strong bg-card lg:h-42.5">{children}</div>
    </div>
  );
}

const ROW = "flex h-12 items-center gap-3 px-4 lg:h-14";

/** The lines between two stages: one down on a phone; from lg, one from each row (56px, then its hairline). */
function Lines({ paths, tip }: { paths: string[]; tip: string }) {
  return (
    <div aria-hidden="true" className="text-brand-ink dark:text-brand">
      <svg viewBox="0 0 12 32" fill="none" stroke="currentColor" strokeWidth="1.5" className="mx-auto mt-3 mb-2 h-8 w-3 lg:hidden"><path d="M6 0V30M1.5 25.5 6 30l4.5-4.5" /></svg>
      <svg viewBox="0 0 96 170" fill="none" stroke="currentColor" strokeWidth="1.5" className="hidden h-42.5 w-24 lg:mt-7.5 lg:block">
        {paths.map((path) => <path key={path} d={path} />)}
        <path d={tip} />
      </svg>
    </div>
  );
}

const ACROSS = ["M8 28.5H88", "M8 85.5H88", "M8 142.5H88"];
const MERGE = ["M8 28.5H48V142.5H8", "M8 85.5H88"];
const arrow = (y: number) => `M82 ${y - 6}l6 6-6 6`;

/** Where the money goes: customers, a deposit address for each, and the one treasury every address pays. */
export function MoneyPath({ className }: { className?: string }) {
  return (
    <figure className={className}>
      <div role="img" aria-label={LABEL} className="lg:grid lg:grid-cols-[minmax(0,1fr)_6rem_minmax(0,1fr)_6rem_minmax(0,1fr)]">
        <Stage name="Your customers pay">
          {PAYMENTS.map(({ customer, amount, coin }) => (
            <div key={customer} className={ROW}><Coin name={coin} className="size-6" /><span className="flex-1 font-medium">{amount}</span><span className="text-sm text-muted-foreground">{customer}</span></div>
          ))}
        </Stage>
        <Lines paths={ACROSS} tip={[28.5, 85.5, 142.5].map(arrow).join("")} />
        <Stage name="Each to an address of their own">
          {PAYMENTS.map(({ customer, address }) => (
            <div key={customer} className={cn(ROW, "justify-between")}><Short>{address}</Short><span className="text-sm text-muted-foreground">{customer}&rsquo;s address</span></div>
          ))}
        </Stage>
        <Lines paths={MERGE} tip={arrow(85.5)} />
        <Stage name="All of it goes to you">
          <div className="flex h-full items-center gap-4 p-4 lg:px-6">
            <TreasuryMark className="size-12" />
            <span><span className="block text-lg font-medium">Your treasury</span><span className="block text-sm text-muted-foreground">A wallet or Safe you control</span></span>
          </div>
        </Stage>
      </div>
      <figcaption className="mt-5 text-sm text-pretty text-muted-foreground">Phala Pay gives each customer an address, watches the chain, and tells your server what to credit. It never holds the money.</figcaption>
    </figure>
  );
}
