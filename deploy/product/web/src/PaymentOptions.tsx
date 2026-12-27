import type { NetworkPaymentOption } from "@phala/pay";
import { PaymentOptionPicker, type Appearance } from "@phala/pay-react";
import type { ReactNode } from "react";
import { Skeleton } from "@/components/ui/skeleton";
import type { Asset, Network } from "./api.js";
import { QueryState, type QueryView } from "./queryView.js";
import { percent } from "./format.js";

/** The site's network, with its tokens' terms, as the SDK's payment options carry it. */
export type SiteOption = NetworkPaymentOption<Network>;

/**
 * Each token on each network with its price terms, shown even with one option, so the customer
 * sees what they pay with (a test token, on a testnet) before paying. While the networks load, a
 * placeholder of the options' size keeps their place.
 */
export function PaymentOptions({
  networks,
  options,
  option,
  onChange,
  appearance,
}: {
  networks: QueryView<Network[]>;
  options: SiteOption[];
  option: SiteOption | undefined;
  onChange: (option: SiteOption) => void;
  appearance: Appearance;
}) {
  return (
    <OptionsState networks={networks} options={options} appearance={appearance}>
      <PaymentOptionPicker
        options={options}
        value={option}
        onChange={onChange}
        renderDetail={(each) => <TokenTerms asset={each.token} />}
        appearance={appearance}
      />
    </OptionsState>
  );
}

/** `children` once the networks offer an option; until then their placeholder, error, or absence. */
export function OptionsState({
  networks,
  options,
  appearance,
  children,
}: {
  networks: QueryView<Network[]>;
  options: SiteOption[];
  appearance: Appearance;
  children: ReactNode;
}) {
  if (networks.data === undefined && networks.error !== null) {
    return <QueryState view={networks} />;
  }
  if (networks.data !== undefined && options.length === 0) {
    return (
      <>
        <p className="text-sm text-muted-foreground">No network accepts payments right now.</p>
        <QueryState view={networks} />
      </>
    );
  }
  return (
    <>
      {networks.data === undefined ? <OptionsSkeleton appearance={appearance} /> : children}
      <QueryState view={networks} />
    </>
  );
}

/**
 * The options' places: the token and network fields and the line of terms under them, drawn with the
 * SDK's own classes so that each is as tall as what replaces it.
 */
export function OptionsSkeleton({ appearance }: { appearance: Appearance }) {
  return (
    <div className="pp-root" data-theme={appearance.theme ?? "light"} aria-hidden="true">
      <div className="pp-options">
        <div className="pp-options__fields">
          {["Token", "Network"].map((label) => (
            <div key={label} className="pp-select">
              <span className="pp-select__label">{label}</span>
              <div className="pp-select__trigger">
                <Skeleton className="h-5 w-24" />
              </div>
            </div>
          ))}
        </div>
        <div className="pp-options__detail">
          <Skeleton className="h-[1lh] w-32" />
        </div>
      </div>
    </div>
  );
}

/**
 * The chosen token's terms, one line under the fields: its price (a stablecoin is valued at $1.00;
 * any other token at the market rate, which a quote locks), then the demo merchant's bonus.
 */
export function TokenTerms({ asset }: { asset: Asset | undefined }) {
  if (asset === undefined) {
    return null;
  }
  return (
    <span className="tabular-nums">
      <span data-testid="token-price">{asset.pricing === "stablecoin" ? `$1.00 per ${asset.symbol}` : "Market rate"}</span>
      {asset.bonus_bps > 0 && (
        <>
          {" · "}
          <span className="text-success" data-testid="token-bonus">
            +{percent(asset.bonus_bps)} bonus
          </span>
        </>
      )}
    </span>
  );
}
