import { Check } from "lucide-react";
import { Fragment } from "react";
import { CodeWindow, HighlightedLines } from "@/components/code";
import { cn } from "@/lib/utils";
import event from "../snippets/deposit-credited.json?highlight";
import { CheckoutRoot, MethodTabs, Status, Summary } from "./checkout.js";
import { Money, Scene, Short, Window } from "./parts.js";

const LABEL = "Example payment. A customer tops up $25.00 on Acme Cloud with 25 USDC on Base, and the checkout shows it credited. "
  + "Acme's server gets a signed deposit.credited event, and the funds wait at the deposit address until Acme sweeps them to its treasury.";

/** Layers of one place: the finished state on top, the states before it only while the scene plays. */
const LAYERS = "grid [&>*]:col-start-1 [&>*]:row-start-1";

/** The customer's page: the checkout from waiting, to received, to credited. */
function Customer() {
  return (
    <Window title="Acme Cloud" aside="Add credits" className="h-full">
      <CheckoutRoot className="p-4 sm:p-5">
        <Summary />
        <div className={LAYERS}>
          <div className="scene-paid">
            <Status credited>Payment credited</Status>
            <div className="grid grid-cols-[1fr_auto] gap-y-3 border-t pt-4 [&>:nth-child(even)]:text-right">
              <span className="text-muted-foreground">Credit</span><span className="font-medium">+$25.00</span>
              <span className="text-muted-foreground">New balance</span><span className="font-medium">$67.50</span>
              <span className="text-muted-foreground">Transaction</span><Short>0x5c1e…9a04</Short>
            </div>
            <span className="pp-button pp-button--secondary mt-6"><span>Start a new top-up</span></span>
          </div>
          <div className="scene-waiting opacity-0">
            <Status countdown="14:52">Waiting for your payment</Status>
            <MethodTabs selected="Wallet" />
            <span className="scene-press pp-button"><span>Pay with your wallet</span></span>
            <p className="pp-message mt-4">Any other eligible payment is credited at the market rate.</p>
          </div>
          <div className="scene-received opacity-0">
            <Status>Received, 1 confirmation. Crediting in about 7 seconds</Status>
          </div>
        </div>
      </CheckoutRoot>
    </Window>
  );
}

/** The event in brief, for a phone: a panel no taller than what it says, waiting or not. */
const BRIEF = [["type", "deposit.credited"], ["client", "team-42"], ["amount", "2500 usd"]];

/** The merchant's server: the signed event it receives. */
function Server() {
  return (
    <CodeWindow className="flex flex-col" header={<><span className="text-sm font-medium">Your server</span><span className="ml-auto pr-2 font-mono text-xs text-code-muted">POST /webhooks/phala-pay</span></>}
      footer={
        <span className={cn(LAYERS, "items-center")}>
          <span className="scene-event flex items-center gap-2 text-code-foreground"><Check className="size-4 text-brand" /> Signature verified, credit applied</span>
          <span className="scene-listening opacity-0">Waiting for a signed event</span>
        </span>
      }>
      <div className={cn(LAYERS, "flex-1 px-4 py-3.5 font-mono text-xs/relaxed sm:px-5 2xl:text-mono")}>
        <span className="scene-event grid grid-cols-[4.5rem_minmax(0,1fr)] md:hidden">
          {BRIEF.map(([key, value]) => <Fragment key={key}><span className="text-code-muted">{key}</span><span>{value}</span></Fragment>)}
        </span>
        <pre className="scene-event overflow-hidden max-md:hidden"><code><HighlightedLines lines={event.lines} /></code></pre>
        <span className="scene-listening text-code-muted opacity-0">Listening for events…</span>
      </div>
    </CodeWindow>
  );
}

/** Where the 25 USDC is: the wallet, then the deposit address, where it waits until the merchant sweeps it to the treasury. */
function Funds() {
  return (
    <Window title="25 USDC" aside={
      <span className={cn(LAYERS, "justify-items-end")}>
        <span className="scene-swept">Swept to your treasury</span>
        <span className="scene-held opacity-0">Credited, ready to sweep</span>
      </span>
    }>
      <div className="px-4 pt-7 pb-5 sm:px-5">
        <div className="relative mx-3 h-px bg-border-strong">
          <span className="absolute -top-1.5 -left-1.5 size-3 rounded-[25%] bg-muted ring-1 ring-input" />
          <span className="absolute -top-1.5 left-1/2 -ml-1.5 size-3 rounded-[25%] bg-muted ring-1 ring-input" />
          <span className="absolute -top-1.5 -right-1.5 size-3 rounded-[25%] bg-muted ring-1 ring-input" />
          <span className="@container absolute inset-x-0 -top-2.5">
            <Money className="scene-hop -ml-2.5 block size-5 [transform:translateX(100cqw)]" />
          </span>
          {/* The merchant's own step, on the way to the treasury. */}
          <span className="absolute top-0 left-3/4 -translate-1/2"><span className="scene-sweep block rounded-md border border-input bg-card px-2.5 py-1 text-sm font-medium whitespace-nowrap">You sweep</span></span>
        </div>
        <div className="mt-5 grid grid-cols-3 text-muted-foreground">
          <span>Wallet</span><span className="text-center">Deposit address</span><span className="text-right font-medium text-foreground">Treasury</span>
        </div>
      </div>
    </Window>
  );
}

/** One payment on the lime stage: what the customer sees, what the server gets, where the money goes. */
export function HeroScene() {
  return (
    <Scene loop label={LABEL} className="relative overflow-hidden rounded-2xl bg-stage p-5 md:p-10" toggle="right-5 bottom-5 md:right-10 md:bottom-10">
      {/* A frame of slots, one tile deep on every side: the tiles round to a whole number (src/index.css), and the middle covers the rest. */}
      <span aria-hidden="true" className="stage-slots absolute inset-0" />
      <div className="relative grid gap-4 bg-stage md:grid-cols-[minmax(0,5fr)_minmax(0,6fr)] md:gap-5">
        <Customer />
        <Server />
        <div className="min-w-0 md:col-span-2"><Funds /></div>
        <p className="flex h-9 items-center text-sm font-medium text-brand-foreground dark:text-foreground">Example payment</p>
      </div>
    </Scene>
  );
}
