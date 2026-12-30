// What the pictures of the product share: the coins, a panel, a shortened address, and the treasury's
// marker. Still, flat, and drawn in the page's tokens; every value in them is an example.
import { AssetIcon, NetworkIcon } from "@phala/pay-react";
import { Landmark } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

const COINS = {
  usdc: <AssetIcon asset="usdc" />, usdt: <AssetIcon asset="usdt" />, pha: <AssetIcon asset="pha" />,
  ethereum: <NetworkIcon chainId={1} />, base: <NetworkIcon chainId={8453} />,
};
export type CoinName = keyof typeof COINS;

/** The SDK's token and network marks, once per page; every `Coin` refers to them. */
export function CoinSprite() {
  return (
    <svg aria-hidden="true" width="0" height="0" className="absolute">
      {Object.entries(COINS).map(([name, icon]) => <symbol key={name} id={`coin-${name}`} viewBox="0 0 18 18">{icon}</symbol>)}
    </svg>
  );
}

/** A token's or a network's mark, decorative: its name is beside it. */
export function Coin({ name, className }: { name: CoinName; className?: string }) {
  return <svg aria-hidden="true" className={cn("size-5 shrink-0 rounded-full ring-1 ring-foreground/15", className)}><use href={`#coin-${name}`} /></svg>;
}

/** An address or a hash, shortened: sample data, never whole, so no one can pay it. */
export function Short({ children }: { children: string }) {
  return <span className="font-mono text-mono whitespace-nowrap">{children}</span>;
}

/** The treasury's marker, the one lime mark beside the path to it. */
export function TreasuryMark({ className }: { className?: string }) {
  return (
    <span aria-hidden="true" className={cn("flex size-8 shrink-0 items-center justify-center bg-brand text-brand-foreground", className)}>
      <Landmark strokeWidth={1.75} className="size-1/2" />
    </span>
  );
}

/** A panel of the product: a title row over its rows. */
export function Panel({ title, aside, className, children }: { title: ReactNode; aside?: ReactNode; className?: string; children: ReactNode }) {
  return (
    <div className={cn("w-full min-w-0 divide-y border border-border-strong bg-card text-card-foreground", className)}>
      <div className="flex h-11 items-center justify-between gap-3 px-4">
        <span className="min-w-0 truncate font-medium">{title}</span>
        {aside !== undefined && <span className="flex shrink-0 items-center gap-1.5 text-muted-foreground">{aside}</span>}
      </div>
      {children}
    </div>
  );
}
