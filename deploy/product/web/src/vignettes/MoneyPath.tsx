import { Eye, Landmark } from "lucide-react";
import { cn } from "@/lib/utils";
import { Coin, Money, Scene, Short, Slots, type CoinName } from "./parts.js";

const LABEL = "Three customers each pay their own deposit address. Every deposit address leads to one place, your treasury. "
  + "Phala Pay only reads the chain and signs events; no path leads from it to the money.";

const CUSTOMERS: { id: string; pays: string; coin: CoinName; network: CoinName; address: string }[] = [
  { id: "team-41", pays: "25 USDC", coin: "usdc", network: "base", address: "0x7A3f…c21E" },
  { id: "team-42", pays: "100 USDT", coin: "usdt", network: "ethereum", address: "0x19bC…04Fd" },
  { id: "team-43", pays: "800 PHA", coin: "pha", network: "ethereum", address: "0xE5d0…77a9" },
];
/** Each customer's money a third of the loop after the one before. */
const LATER = ["", "scene-later-1", "scene-later-2"];

const NODE = "flex h-22 min-w-0 items-center gap-3.5 rounded-xl border bg-card px-4 text-sm";

/** A straight rail between two nodes: down on a phone, across from lg, the money running along it. */
function Rail({ later }: { later: string | undefined }) {
  return (
    <span aria-hidden="true" className="relative mx-auto block h-10 w-px bg-border-strong lg:mx-0 lg:h-px lg:w-full">
      <span className="absolute inset-y-0 -left-1.5 w-3 [container-type:size] lg:hidden"><Money className="scene-run-y block opacity-0" /></span>
      <span className="absolute inset-x-0 -top-1.5 hidden h-3 [container-type:inline-size] lg:block"><Money className={cn("scene-run-x block opacity-0", later)} /></span>
    </span>
  );
}

/** The three rails that become one, from lg: rows of 88px, 16px apart. */
const MERGE = ["M0 44C80 44 80 148 160 148", "M0 148H160", "M0 252C80 252 80 148 160 148"];

/**
 * Where the money goes: customers, their deposit addresses, and the one treasury every address pays;
 * the service beside the path, never on it. A row per customer from lg; on a phone, one customer's.
 */
export function MoneyPath() {
  return (
    <Scene loop label={LABEL} className="pb-14 lg:pb-0" toggle="right-3 bottom-3 lg:right-2 lg:bottom-1.5">
      <div className="lg:grid lg:grid-cols-[minmax(0,1fr)_4rem_minmax(0,1.1fr)_160px_minmax(0,1.15fr)] lg:gap-y-4 xl:grid-cols-[minmax(0,1fr)_7rem_minmax(0,1fr)_160px_minmax(0,1.1fr)]">
        <p className="mb-3 text-sm text-muted-foreground lg:mb-0">Your customers</p>
        <p className="col-start-3 row-start-1 hidden text-sm text-muted-foreground lg:block">Their deposit addresses</p>
        <p className="col-start-5 row-start-1 hidden text-sm text-muted-foreground lg:block">You</p>
        {CUSTOMERS.map(({ id, pays, coin, network, address }, row) => (
          <div key={id} className={cn("lg:contents", row > 0 && "hidden")}>
            <div className={cn(NODE, "col-start-1")}>
              <Coin name={coin} className="size-8" />
              <span className="min-w-0"><span className="block font-medium">{pays}</span><span className="block text-muted-foreground">from {id}</span></span>
            </div>
            <span className="flex items-center lg:col-start-2"><Rail later={LATER[row]} /></span>
            <div className={cn(NODE, "border-dashed border-input lg:col-start-3")}>
              <Money className={cn("size-8", "ring-0")} />
              <span className="min-w-0"><Short>{address}</Short><span className="flex items-center gap-1.5 text-muted-foreground"><Coin name={network} className="size-4" /> Can only pay you</span></span>
            </div>
          </div>
        ))}
        <svg aria-hidden="true" width="160" height="296" viewBox="0 0 160 296" fill="none" className="col-start-4 row-span-3 row-start-2 hidden lg:block">
          {MERGE.map((path, row) => (
            <g key={path}>
              <path d={path} className="stroke-border-strong" />
              {/* A zero-length dash with a square cap: a lime square running along the curve. */}
              <path d={path} pathLength="100" strokeWidth="11" strokeLinecap="square" strokeDasharray="0.01 99.99" strokeLinejoin="round" className={cn("scene-dash stroke-brand opacity-0 [[data-playing]_&]:opacity-100", LATER[row])} />
            </g>
          ))}
        </svg>
        <span className="flex items-center lg:hidden"><Rail later={undefined} /></span>
        <div className="flex flex-col rounded-xl border border-brand/60 bg-card p-5 text-sm lg:col-start-5 lg:row-span-3 lg:row-start-2">
          <div className="flex items-center gap-3">
            <Landmark aria-hidden="true" strokeWidth={1.75} className="size-5 text-brand" />
            <span className="text-base font-semibold">Your treasury</span>
          </div>
          <span className="mt-1 text-muted-foreground">A wallet or Safe you control</span>
          <Slots count={32} filled={21} className="mt-6 grid-cols-8 sm:grid-cols-16 lg:mt-auto lg:grid-cols-8 2xl:[&>:nth-child(n+25)]:hidden" />
        </div>
        <div className="mt-6 flex items-start gap-3 rounded-xl border border-dashed px-4 py-3.5 text-sm text-muted-foreground lg:col-span-full lg:mt-2 lg:items-center">
          <Eye aria-hidden="true" strokeWidth={1.75} className="mt-0.5 size-4 shrink-0 lg:mt-0" />
          <span><span className="font-medium text-foreground">Phala Pay</span> reads the chain and signs events. It holds no key to the money.</span>
        </div>
      </div>
    </Scene>
  );
}
