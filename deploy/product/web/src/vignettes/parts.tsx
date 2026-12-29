// What the product scenes share: the frame that describes and pauses them, windows, coins, and the
// site's one motif, drawn from the mark: money is the lime square, and a slot is where it can go.
import { AssetIcon, NetworkIcon } from "@phala/pay-react";
import { Pause, Play } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

/**
 * A product scene: an illustration, read out as `label` (its parts are drawings of controls, not
 * controls). A `loop` one plays while in view (src/vignettes/play.ts) and has a pause button, which
 * only shows where motion is welcome; `toggle` places it.
 */
export function Scene({ label, loop = false, toggle = "right-3 bottom-3", className, children }: { label: string; loop?: boolean; toggle?: string; className?: string; children: ReactNode }) {
  return (
    <figure data-scene={loop ? "" : undefined} className="relative h-full min-w-0">
      <div role="img" aria-label={label} className={className}>{children}</div>
      {loop && (
        <button type="button" hidden data-scene-toggle aria-label="Pause animations" aria-pressed="false"
          className={cn("group absolute inline-flex size-9 items-center justify-center rounded-md border bg-card text-muted-foreground transition-colors before:absolute before:-inset-1 hover:text-foreground motion-reduce:hidden [&[hidden]]:hidden", toggle)}>
          <Pause aria-hidden="true" className="size-4 group-aria-pressed:hidden" />
          <Play aria-hidden="true" className="hidden size-4 group-aria-pressed:block" />
        </button>
      )}
    </figure>
  );
}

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
  return <svg aria-hidden="true" className={cn("size-5 shrink-0 rounded-full ring-1 ring-foreground/10", className)}><use href={`#coin-${name}`} /></svg>;
}

/** The money: the mark's lime square, edged so it holds its shape on a light surface. */
export function Money({ className }: { className?: string }) {
  return <span aria-hidden="true" className={cn("inline-block size-3 shrink-0 rounded-[25%] bg-brand ring-1 ring-foreground/25", className)} />;
}

/** Rows of slots, the first `filled` holding money. The last one filled is the newest. */
export function Slots({ count, filled, className }: { count: number; filled: number; className?: string }) {
  return (
    <span aria-hidden="true" className={cn("grid gap-1.5", className)}>
      {Array.from({ length: count }, (_, index) => (
        <span key={index} className="aspect-square rounded-[25%] bg-foreground/10">
          {index < filled && <span className={cn("block size-full rounded-[25%] bg-brand", index === filled - 1 && "scene-fill")} />}
        </span>
      ))}
    </span>
  );
}

/** A window of the product: a title row over its content. */
export function Window({ title, aside, className, children }: { title: ReactNode; aside?: ReactNode; className?: string; children: ReactNode }) {
  return (
    <div className={cn("min-w-0 overflow-hidden rounded-xl border bg-card text-sm text-card-foreground shadow-frame", className)}>
      <div className="flex min-h-12 items-center justify-between gap-3 border-b px-4 py-2 sm:px-5">
        <span className="min-w-0 truncate font-medium">{title}</span>
        {aside !== undefined && <span className="shrink-0 text-muted-foreground tabular-nums">{aside}</span>}
      </div>
      {children}
    </div>
  );
}

/** An address or a hash, shortened: sample data, never whole, so no one can pay it. */
export function Short({ children }: { children: string }) {
  return <span className="font-mono text-mono whitespace-nowrap">{children}</span>;
}
