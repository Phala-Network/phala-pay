import { Check } from "lucide-react";
import { cn } from "@/lib/utils";
import { Money, Scene } from "./parts.js";

const REFUND = ["Requested", "Paid from your Safe", "Verified when final"];

/** A block of the chain, by number; `replaced` is one a reorganization dropped. */
function Block({ number, paid = false, replaced = false }: { number: number; paid?: boolean; replaced?: boolean }) {
  return (
    <span className={cn("flex h-11 items-center justify-center gap-1.5 rounded-lg border bg-muted font-mono text-xs", replaced && "border-dashed border-destructive bg-transparent text-muted-foreground")}>
      {number}{paid && <Money className="size-3" />}
    </span>
  );
}

/** A refund the merchant pays and the service verifies; and a reorg, the block that held a payment replaced. */
export function ReversalScene() {
  return (
    <Scene label="Two examples. A refund: requested, paid from your Safe, verified when final, then the deposit.refunded event. A reorg: the block that held a payment is replaced, then the deposit.reversed event."
      className="grid h-full gap-4 text-sm sm:grid-cols-2">
      <div className="flex h-full flex-col justify-between gap-4 rounded-xl border bg-card p-5 shadow-frame">
        <span className="font-medium">Refund, $10.00</span>
        <div className="flex flex-1 flex-col justify-evenly">
          {REFUND.map((step, index) => (
            <div key={step} className="flex gap-3">
              <span className="flex flex-col items-center">
                <span className="flex size-5 items-center justify-center rounded-[25%] bg-brand text-brand-foreground"><Check strokeWidth={3} className="size-3" /></span>
                {index < REFUND.length - 1 && <span className="h-5 w-px bg-border-strong" />}
              </span>
              {step}
            </div>
          ))}
        </div>
        <span className="border-t pt-4 font-mono text-mono">deposit.refunded</span>
      </div>
      <div className="flex h-full flex-col justify-between gap-4 rounded-xl border bg-card p-5 shadow-frame">
        <span className="font-medium">Reorg before finality</span>
        <div className="grid flex-1 grid-cols-4 content-evenly gap-x-2 gap-y-2">
          <Block number={101} /><Block number={102} /><Block number={103} paid replaced /><Block number={104} replaced />
          <span className="col-start-2 row-span-2 row-start-2 -mt-2 -mr-2 mb-5.5 ml-[50%] rounded-bl-lg border-b border-l border-border-strong" />
          <span className="col-span-2 col-start-3 text-center text-sm/5 text-destructive">Replaced</span>
          <span className="col-start-3 grid"><Block number={103} /></span><Block number={104} />
        </div>
        <span className="border-t pt-4 font-mono text-mono">deposit.reversed</span>
      </div>
    </Scene>
  );
}
