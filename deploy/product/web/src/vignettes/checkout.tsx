// The checkout as @phala/pay-react draws it (sdk/js-react/src/Checkout.tsx, PaymentOptionPicker.tsx),
// in its own classes and words, still: the real component needs a quote to show.
import { encode } from "uqr";
import { ChevronDown, CircleCheck } from "lucide-react";
import type { ReactNode } from "react";
import { Coin } from "./parts.js";

/** The SDK's root, which takes the page's tokens (src/index.css) in either theme. */
export function CheckoutRoot({ className, children }: { className?: string; children: ReactNode }) {
  return <div className={`pp-root ${className ?? ""}`} data-theme="light">{children}</div>;
}

export function Summary() {
  return (
    <div className="pp-summary">
      <div className="pp-summary__amount"><Coin name="usdc" /> 25 USDC</div>
      <div className="pp-summary__meta">$25.00 · <span className="pp-summary__network"><Coin name="base" className="size-4" /> Base</span></div>
    </div>
  );
}

export function Status({ children, countdown, credited = false }: { children: ReactNode; countdown?: string; credited?: boolean }) {
  return (
    <div className="pp-status" data-tone={credited ? "success" : "neutral"}>
      <span className="pp-status__text">
        <span className="pp-status__line">
          {credited && <span className="pp-status__icon"><CircleCheck className="size-4" /></span>}
          <span>{children}</span>
        </span>
      </span>
      {countdown !== undefined && <span className="pp-status__countdown">{countdown}</span>}
    </div>
  );
}

export function MethodTabs({ selected }: { selected: "Wallet" | "QR code" | "Manual" }) {
  return (
    <div className="pp-tabs">
      {["Wallet", "QR code", "Manual"].map((method) => (
        <span key={method} className="pp-tabs__tab inline-flex items-center border-b-2" data-selected={method === selected ? "" : undefined}>{method}</span>
      ))}
    </div>
  );
}

function Select({ label, coin, value }: { label: string; coin: "usdc" | "base"; value: string }) {
  return (
    <div className="pp-select">
      <span className="pp-select__label">{label}</span>
      <span className="pp-select__trigger"><Coin name={coin} /> <span className="pp-select__value">{value}</span><ChevronDown className="pp-select__chevron size-4" /></span>
    </div>
  );
}

export function OptionPicker() {
  return (
    <div className="pp-options">
      <div className="pp-options__fields">
        <Select label="Token" coin="usdc" value="USDC" />
        <Select label="Network" coin="base" value="Base" />
      </div>
    </div>
  );
}

/** A QR code that opens this site's demo: a sample must never be payable. */
export function SampleQr() {
  const { data, size } = encode("https://pay.phala.com/#demo", { ecc: "M", border: 4 });
  const path = data.flatMap((row, y) => row.flatMap((dark, x) => (dark ? [`M${x} ${y}h1v1h-1z`] : []))).join("");
  return (
    <svg className="pp-qr__code size-44" viewBox={`0 0 ${size} ${size}`} shapeRendering="crispEdges">
      <path d={path} fill="#000" />
    </svg>
  );
}
