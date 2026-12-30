// A picture of the product for each feature on the home page, in the page's order (FEATURES).
import { ArrowRight, Check, ChevronDown, Lock, QrCode } from "lucide-react";
import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import type { FeaturePicture } from "../content/site.js";
import { Coin, Panel, Short, TreasuryMark, type CoinName } from "./parts.js";

/** One height for every feature's picture, so a row's texts start on one line. A picture's parts answer to its own width. */
function Picture({ label, className, children }: { label: string; className?: string; children: ReactNode }) {
  return (
    <div role="img" aria-label={label} className={cn("@container flex h-68 items-center justify-center border-b bg-surface px-5 text-sm sm:px-6 lg:px-8", className)}>
      {children}
    </div>
  );
}

const ROW = "flex h-12 items-center gap-3 px-4";

function Choice({ label, coin, value }: { label: string; coin: CoinName; value: string }) {
  return (
    <span className="flex h-10 items-center gap-2 border border-input px-3">
      <span className="flex-1 text-muted-foreground">{label}</span><Coin name={coin} />{value}<ChevronDown className="size-4 text-muted-foreground" />
    </span>
  );
}

function CheckoutPicture() {
  return (
    <Picture className="gap-4" label="Example checkout in two steps. The customer chooses USDC on Base and presses Pay 25 USDC. Then the checkout shows a QR code and counts down while it waits for the payment.">
      <Panel title="Add credits" aside="$25.00" className="hidden max-w-72 @lg:block">
        <div className="flex h-44 flex-col justify-between p-4">
          <Choice label="Token" coin="usdc" value="USDC" />
          <Choice label="Network" coin="base" value="Base" />
          <span className="flex h-10 items-center justify-center bg-foreground font-medium text-background">Pay 25 USDC</span>
        </div>
      </Panel>
      <Panel title={<span className="flex items-center gap-2"><Coin name="usdc" /> 25 USDC</span>} aside="on Base" className="max-w-72">
        {/* An icon, not a code: nothing here can be scanned or paid. */}
        <div className="flex h-44 flex-col items-center justify-between p-4">
          <QrCode strokeWidth={1.25} className="size-26" />
          <span className="flex w-full justify-between"><span>Waiting for payment</span><span className="text-muted-foreground tabular-nums">14:52</span></span>
        </div>
      </Panel>
    </Picture>
  );
}

const CREDITS: { paid: string; coin: CoinName; network: string; credit: string }[] = [
  { paid: "40 USDC", coin: "usdc", network: "Base", credit: "+$40.00" },
  { paid: "120 USDT", coin: "usdt", network: "Ethereum", credit: "+$120.00" },
  { paid: "15 USDC", coin: "usdc", network: "Ethereum", credit: "+$15.00" },
];

function AddressPicture() {
  return (
    <Picture label="Example. Alice has one deposit address, the same on Ethereum and Base. It has received 40 USDC, 120 USDT, and 15 USDC, each credited in dollars.">
      <Panel title="Alice’s address" aside={<><Coin name="ethereum" className="hidden @2xs:block" /><Coin name="base" className="hidden @2xs:block" /><Short>0x7A3f…c21E</Short></>} className="max-w-md">
        {CREDITS.map(({ paid, coin, network, credit }) => (
          <div key={credit} className={ROW}>
            <Coin name={coin} /><span className="flex-1">{paid} <span className="text-muted-foreground">on {network}</span></span><span className="font-medium tabular-nums">{credit}</span>
          </div>
        ))}
      </Panel>
    </Picture>
  );
}

function PricePicture() {
  return (
    <Picture label="Example quote. $20.00 is 800 PHA, and the price is locked for 14 minutes 52 seconds. Paid in time, $20.00 is credited. Paid late, the market rate is.">
      <Panel title="$20.00" aside={<><Coin name="pha" /><span className="font-medium text-foreground">800 PHA</span></>} className="max-w-md">
        <div className="px-4 py-3.5">
          <span className="flex items-center gap-2"><Lock strokeWidth={1.75} className="size-4" /><span className="flex-1">Price locked</span><span className="tabular-nums">14:52</span></span>
          <span className="mt-3 block h-1 bg-border-strong"><span className="block h-full w-3/4 bg-foreground" /></span>
        </div>
        <div className={ROW}><span className="flex-1 text-muted-foreground">Paid in time</span><span className="font-medium">$20.00 credited</span></div>
        <div className={ROW}><span className="flex-1 text-muted-foreground">Paid late</span><span className="font-medium">Market rate credited</span></div>
      </Panel>
    </Picture>
  );
}

const EVENTS = [
  { type: "deposit.credited", customer: "Alice", amount: "+$25.00" },
  { type: "deposit.refunded", customer: "Bob", amount: "−$10.00" },
  { type: "deposit.reversed", customer: "Carol", amount: "−$20.00" },
];

function EventsPicture() {
  return (
    <Picture label="Example. Three signed webhooks, each one line in your ledger: a credit adds $25.00 for Alice, a refund takes $10.00 from Bob, and a payment that a reorg replaced takes $20.00 back from Carol.">
      <Panel title="Signed webhook" aside="Your ledger" className="max-w-md">
        {EVENTS.map(({ type, customer, amount }) => (
          <div key={type} className={ROW}>
            <Short>{type}</Short><ArrowRight strokeWidth={1.75} className="hidden size-4 shrink-0 text-muted-foreground @3xs:block" />
            <span className="flex-1 text-right text-muted-foreground max-sm:hidden">{customer}</span><span className="w-16 text-right font-medium whitespace-nowrap tabular-nums max-sm:flex-1">{amount}</span>
          </div>
        ))}
      </Panel>
    </Picture>
  );
}

const MERCHANTS = ["Acme", "Bloom", "Cobalt"];
const BOX = "flex w-full items-center justify-center gap-2 border border-border-strong bg-card";

function MerchantsPicture() {
  return (
    <Picture label="Example. One Phala Pay instance holds three merchants’ accounts, Acme, Bloom, and Cobalt. Each account pays its own treasury.">
      <div className="w-full max-w-md">
        <span className={cn(BOX, "h-11 font-medium")}>Your Phala Pay instance</span>
        <div className="grid grid-cols-3 gap-x-3 sm:gap-x-4">
          {MERCHANTS.map((name) => (
            <div key={name} className="flex flex-col items-center">
              <span className="h-5 w-px bg-input" />
              <span className={cn(BOX, "h-15 flex-col gap-0")}><span className="font-medium">{name}</span><span className="text-muted-foreground">Account</span></span>
              <span className="h-5 w-px bg-brand-ink dark:bg-brand" />
              <span className={cn(BOX, "h-20 flex-col gap-2")}><TreasuryMark className="size-7" /><span>Its treasury</span></span>
            </div>
          ))}
        </div>
      </div>
    </Picture>
  );
}

const MEASURED = [
  { name: "App", value: "0x3f9a…d1c7" },
  { name: "Code", value: "sha256:81be…40f2" },
  { name: "Webhook key", value: "whpk_Yk3…9Q=" },
];

function AttestationPicture() {
  const columns = "grid grid-cols-[1fr_auto_1rem] items-center gap-3 px-4 @lg:grid-cols-[1fr_8.5rem_8.5rem_1rem]";
  return (
    <Picture label="Example. The app, the code, and the webhook key you expect, beside those the running service attests: all three match.">
      <div className="w-full max-w-lg divide-y border border-border-strong bg-card">
        <div className={cn(columns, "h-11 text-muted-foreground")}><span /><span className="hidden @lg:inline">You expect</span><span><span className="@lg:hidden">Running, as you expect</span><span className="hidden @lg:inline">It is running</span></span></div>
        {MEASURED.map(({ name, value }) => (
          <div key={name} className={cn(columns, "h-12")}>
            <span>{name}</span><span className="hidden @lg:inline"><Short>{value}</Short></span><Short>{value}</Short><Check strokeWidth={2.5} className="size-4 text-success" />
          </div>
        ))}
      </div>
    </Picture>
  );
}

export const FEATURE_PICTURES = {
  checkout: CheckoutPicture, address: AddressPicture, price: PricePicture,
  events: EventsPicture, merchants: MerchantsPicture, attestation: AttestationPicture,
} satisfies Record<FeaturePicture, () => ReactNode>;
