import { Coin, Money, Scene, Short, Window } from "./parts.js";

const CREDITS = [
  { amount: "+$40.00", paid: "40 USDC", coin: "usdc", network: "Base" },
  { amount: "+$120.00", paid: "120 USDT", coin: "usdt", network: "Ethereum" },
  { amount: "+$15.00", paid: "15 USDC", coin: "usdc", network: "Ethereum" },
] as const;

/** One customer's address, the same on both networks, and what has arrived at it. */
export function AddressScene() {
  return (
    <Scene className="h-full" label="Example customer team-42. One deposit address, the same on Ethereum and Base, has received 40 USDC, 120 USDT, and 15 USDC, each credited in dollars.">
      <Window title="team-42" aside="Deposit address" className="h-full">
        <div className="flex items-center gap-3 border-b px-4 py-4 sm:px-5">
          <span className="flex size-10 items-center justify-center rounded-lg border border-dashed border-input"><Money className="size-4" /></span>
          <div className="min-w-0">
            <Short>0x19bC…04Fd</Short>
            <div className="mt-0.5 flex items-center gap-1.5 text-muted-foreground"><Coin name="ethereum" className="size-4" /><Coin name="base" className="-ml-2.5 size-4" /> Ethereum and Base</div>
          </div>
        </div>
        <div className="divide-y px-4 sm:px-5">
          {CREDITS.map(({ amount, paid, coin, network }) => (
            <div key={amount} className="flex items-center gap-3 py-3">
              <Coin name={coin} className="size-6" />
              <span className="min-w-0 flex-1 truncate">{paid} <span className="text-muted-foreground">on {network}</span></span>
              <span className="font-medium tabular-nums">{amount}</span>
            </div>
          ))}
        </div>
      </Window>
    </Scene>
  );
}
