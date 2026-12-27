import { ArrowRight, Check } from "lucide-react";
import { Scene, Window } from "./parts.js";

const EVENTS = [
  { type: "deposit.credited", customer: "team-42", amount: "+$120.00" },
  { type: "deposit.credited", customer: "team-41", amount: "+$25.00" },
  { type: "deposit.refunded", customer: "team-43", amount: "−$10.00" },
  { type: "deposit.reversed", customer: "team-44", amount: "−$50.00" },
];

/** Each signed event beside the ledger line it becomes. */
export function LedgerScene() {
  return (
    <Scene label="Example. Four signed events reach your server, and each becomes one line in your ledger: team-42 plus $120.00, team-41 plus $25.00, team-43 minus $10.00 for a refund, and team-44 minus $50.00 for a payment a reorg removed.">
      <div className="grid gap-4 sm:grid-cols-[minmax(0,1fr)_1.25rem_minmax(0,0.8fr)] sm:items-center sm:gap-3">
        <Window title="Webhooks" aside="Signed">
          <div className="divide-y px-4 sm:px-5">
            {EVENTS.map(({ type, customer }) => (
              <div key={customer} className="flex h-13 items-center gap-2.5 font-mono text-mono whitespace-nowrap">
                <span className="flex size-5 shrink-0 items-center justify-center rounded-[25%] bg-brand text-brand-foreground"><Check strokeWidth={3} className="size-3" /></span>
                {type}
              </div>
            ))}
          </div>
        </Window>
        <ArrowRight aria-hidden="true" className="mx-auto size-5 rotate-90 text-brand-ink sm:rotate-0" />
        <Window title="Your ledger">
          <div className="divide-y px-4 sm:px-5">
            {EVENTS.map(({ customer, amount }) => (
              <div key={customer} className="flex h-13 items-center justify-between gap-3"><span className="text-muted-foreground">{customer}</span><span className="font-medium tabular-nums">{amount}</span></div>
            ))}
          </div>
        </Window>
      </div>
    </Scene>
  );
}
