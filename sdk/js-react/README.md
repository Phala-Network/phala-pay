# @phala/pay-react

`@phala/pay-react` is the React checkout for Phala Pay, self-hosted crypto payments software: components and hooks to take ERC-20 payments and show deposit addresses. The framework-free checkout core is [`@phala/pay`](../js); the merchant backend is [`@phala/pay-server`](../js-server).

```sh
npm install @phala/pay-react @phala/pay react react-dom viem
```

Import `PaymentElement`, `Checkout`, `DepositAddress`, `PaymentOptionPicker`, `NetworkIcon`, `AssetIcon`, and hooks from `@phala/pay-react`, and include `@phala/pay-react/styles.css` once. React 18 (from 18.2) and 19 are supported; React is a peer dependency.

`PaymentElement` is the whole payment, like Stripe's Payment Element with a deferred intent: the
payer picks a token and network, and only on submit does your `createQuote(option, { idempotencyKey })`
create the quote on your backend, with that key as its `Idempotency-Key` (resolving with
`pay.checkoutParams(quote)`); the element then shows its
checkout, with a way back to the options. `PaymentOptionPicker` is that choice on its own: a
"Token" field, then a "Network" field of the networks that take it, each a select-only combobox.

```tsx
import { paymentOptions } from "@phala/pay";
import { PaymentElement } from "@phala/pay-react";
import "@phala/pay-react/styles.css";

<PaymentElement
  options={paymentOptions(config.assets)}
  amount={2500}
  createQuote={(option, { idempotencyKey }) =>
    api.createTopUp({ chain_id: option.chain_id, asset: option.asset, idempotencyKey })
  }
  onSuccess={() => router.refresh()}
/>
```

Every quote pays to the customer's fixed deposit address. `createQuote` is required. Use the
standalone `DepositAddress` for transfers of any amount within its per-transfer limits, at the
market rate. See the [payment element guide](../js/README.md#the-payment-element) for its props and your own submit button.

`Checkout` and `DepositAddress` retain their last view and payer selection during temporary
network/5xx outages, show a neutral reconnecting message, and resume polling without creating a
new payment. Invalid secrets and mismatched addresses retain their normal failure handling.
See [planned upgrades](../../docs/integration.md#ride-out-a-planned-upgrade).

Both components poll about every three seconds (`pollInterval`, in milliseconds), with uniform
±20% jitter on intervals and failure backoff, respecting `Retry-After`. Polling pauses in hidden
tabs and reads immediately when they become visible. Checkout stops after three consecutive
non-terminal 4xx responses other than 408/429, using its existing error state. Success or another
kind of failure resets the count; 404 still stops immediately as `invalid_client_secret`.

After ten minutes without an observed public-view change, `DepositAddress` uses a base interval
of `max(pollInterval, 15000)` milliseconds, so a longer configured interval stays unchanged.
Any change or visibility regain restores the normal interval and resets the idle window.
Its optional `onChange?: (state: ClientDepositAddress) => void` follows Checkout's callback naming:
it receives the full public view after the first successful read and then once per content change,
including payment confirmations and network credit times. Unlike `<Checkout onChange>`, it does
not report loading. Unchanged polls, reconnecting alone, and replacing the
callback do not notify or restart polling. This callback is for your UI; fulfil from your
`deposit.credited` webhook.

```tsx
<DepositAddress
  depositAddress={{ address, networks }}
  clientSecret={clientSecret}
  apiBase="https://pay.example.com"
  pollInterval={3000}
  onChange={(state) => setPayments(state.payments)}
/>
```

See the [component guide](../js/README.md#a-customers-deposit-address) for the other props.

## Networks

Phala's live networks are Ethereum and Base. Self-hosted routes can also use OP Mainnet,
Arbitrum One, Polygon PoS, Avalanche C-Chain, BNB Smart Chain, Unichain, World Chain, Ink,
Celo, Sonic and Monad. See the [network list](../../docs/self-hosting.md#adding-another-evm-network)
for testnets and confirmation timing. The picker uses the browser SDK’s names and shows a letter monogram for the additional networks.

## Chain and token icons

`PaymentElement`, `Checkout`, `DepositAddress`, and `PaymentOptionPicker` include compact inline icons for Ethereum, Base, USDC, USDT,
PHA, and ETH. Testnets reuse their mainnet family artwork. Unknown chains
and assets show a neutral first-letter monogram. Symbols are case-insensitive.

```tsx
import { NetworkIcon, AssetIcon } from "@phala/pay-react";

<NetworkIcon chainId={8453} size={16} />; // decorative beside visible "Base" text
<AssetIcon asset="usdc" size={20} decorative={false} />; // accessible when used alone
```

Import `@phala/pay-react/styles.css` for alignment. The default
size is 18px. Icons use SVG width/height attributes and React elements, so they need no inline
styles, including with `style-src 'self'`. Each logo is a PNG embedded as a `data:` URI in an SVG
`<image>`, so the page requests nothing for it; allow it with `img-src data:` in your CSP.

Framework-free hosts can call `networkIcon(chainId)` or `assetIcon(symbol)` from `@phala/pay`
for decorative SVG markup. Keep the
name visible alongside it; when used alone, supply an accessible label on the host wrapper. Some
logos are square images; `NetworkIcon` and `AssetIcon` draw every logo round, as CoinMarketCap
does, and so does `border-radius: 50%` on your wrapper's `svg`.

The logos are CoinMarketCap's 64px images: each token's own, and for a network the asset
CoinMarketCap shows for it (Ethereum's is ETH's). They are vendored, not fetched at runtime, and
are trademarks of their owners (`THIRD_PARTY_NOTICES`). Regenerate the core and React modules with
`npx -y pnpm@12.6.0 run icons:generate` in `sdk/js`; the script downloads each image, rejects one
whose SHA-256 differs from its pin, and checks that it is a 64x64 PNG.
