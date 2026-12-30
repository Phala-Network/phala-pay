// The checkout as @phala/pay-react draws it (sdk/js-react/src/Checkout.tsx), in its own classes,
// icons, and words, still: the real component needs a quote to show.
import { AssetIcon, NetworkIcon } from "@phala/pay-react";
import { encode } from "uqr";

const LABEL = "Example checkout on a billing page. The customer pays 25 USDC on Base for a $25.00 top-up: a QR code to scan, a countdown, and tabs to pay from a wallet or by a manual transfer instead.";
const METHODS = ["Wallet", "QR code", "Manual"];

/** A QR code that opens this site's demo: a sample must never be payable. */
function SampleQr() {
  const { data, size } = encode("https://pay.phala.com/#demo", { ecc: "M", border: 4 });
  const path = data.flatMap((row, y) => row.flatMap((dark, x) => (dark ? [`M${x} ${y}h1v1h-1z`] : []))).join("");
  return (
    <svg className="pp-qr__code size-44" viewBox={`0 0 ${size} ${size}`} shapeRendering="crispEdges">
      <path d={path} fill="#000" />
    </svg>
  );
}

/** The product's own checkout inside a merchant's page, with sample data, for the hero. */
export function SampleCheckout() {
  return (
    <div role="img" aria-label={LABEL} className="border border-border-strong bg-card text-card-foreground">
      <div className="flex items-center justify-between gap-4 border-b px-5 py-4 sm:px-6">
        <div>
          <p className="font-medium">Add credits</p>
          <p className="text-sm text-muted-foreground">Acme Cloud · Billing</p>
        </div>
        <span className="border px-2 py-0.5 text-sm text-muted-foreground">Example</span>
      </div>
      {/* The page's tokens (src/index.css) theme it, in either theme. */}
      <div className="pp-root p-5 sm:p-6" data-theme="light">
        <div className="pp-summary">
          <div className="pp-summary__amount"><AssetIcon asset="usdc" /> 25 USDC</div>
          <div className="pp-summary__meta">$25.00 · <span className="pp-summary__network"><NetworkIcon chainId={8453} /> Base</span></div>
        </div>
        <div className="pp-status" data-tone="neutral">
          <span className="pp-status__text"><span className="pp-status__line">Waiting for your payment</span></span>
          <span className="pp-status__countdown">14:52</span>
        </div>
        <div className="pp-tabs">
          {METHODS.map((method) => (
            <span key={method} className="pp-tabs__tab inline-flex items-center border-b-2" data-selected={method === "QR code" ? "" : undefined}>{method}</span>
          ))}
        </div>
        <div className="pp-qr"><SampleQr /><p className="pp-qr__caption">Scan with your wallet app.</p></div>
      </div>
    </div>
  );
}
