import { Check } from "lucide-react";
import { CodeWindow, HighlightedLines } from "@/components/code";
import { cn } from "@/lib/utils";
import event from "../snippets/deposit-credited.json?highlight";
import { CheckoutRoot, MethodTabs, Status, Summary } from "./checkout.js";
import { Money, Scene, Short, Window } from "./parts.js";

const LABEL = "Example payment. A customer tops up $25.00 on Acme Cloud with 25 USDC on Base, and the checkout shows it credited. "
  + "Acme's server gets a signed deposit.credited event, and the funds move from the deposit address to Acme's treasury.";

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
            <div className="grid grid-cols-[1fr_auto] gap-y-3 border-t pt-4">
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

/** The merchant's server: the signed event it receives. */
function Server() {
  return (
    <CodeWindow className="flex flex-col" header={<><span className="text-sm font-medium">Your server</span><span className="ml-auto pr-2 font-mono text-xs text-code-muted">POST /webhooks/phala-pay</span></>}
      footer={<span className="scene-event flex items-center gap-2 text-code-foreground"><Check className="size-4 text-brand" /> Signature verified, credit applied</span>}>
      <div className={cn(LAYERS, "flex-1 px-4 py-3.5 font-mono text-xs/relaxed sm:px-5 xl:text-mono")}>
        <pre className="scene-event overflow-hidden"><code><HighlightedLines lines={event.lines} /></code></pre>
        <span className="scene-listening text-code-muted opacity-0">Listening for events…</span>
      </div>
    </CodeWindow>
  );
}

/** Where the 25 USDC is: the wallet, the deposit address, the treasury. */
function Funds() {
  return (
    <Window title="25 USDC" aside={<span className="scene-swept">In your treasury</span>}>
      <div className="px-4 pt-7 pb-5 sm:px-5">
        <div className="relative mx-3 h-px bg-border-strong">
          <span className="absolute -top-1.5 -left-1.5 size-3 rounded-[25%] bg-muted ring-1 ring-input" />
          <span className="absolute -top-1.5 left-1/2 -ml-1.5 size-3 rounded-[25%] bg-muted ring-1 ring-input" />
          <span className="absolute -top-1.5 -right-1.5 size-3 rounded-[25%] bg-muted ring-1 ring-input" />
          <span className="@container absolute inset-x-0 -top-2.5">
            <Money className="scene-hop -ml-2.5 block size-5 [transform:translateX(100cqw)]" />
          </span>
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
    <Scene loop label={LABEL} className="relative overflow-hidden rounded-2xl bg-stage p-4 pb-16 sm:p-8 sm:pb-16">
      <svg aria-hidden="true" className="absolute inset-0 size-full">
        <pattern id="hero-slots" width="40" height="40" patternUnits="userSpaceOnUse"><rect x="14" y="14" width="12" height="12" rx="3" className="fill-stage-line" /></pattern>
        <rect width="100%" height="100%" fill="url(#hero-slots)" />
      </svg>
      <div className="relative grid gap-4 sm:grid-cols-[minmax(0,5fr)_minmax(0,6fr)] sm:gap-5">
        <Customer />
        <Server />
        <div className="min-w-0 sm:col-span-2"><Funds /></div>
      </div>
      <p className="absolute bottom-5 left-4 text-sm font-medium text-brand-foreground sm:left-8 dark:text-foreground">Example payment</p>
    </Scene>
  );
}
