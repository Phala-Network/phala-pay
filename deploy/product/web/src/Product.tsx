import { paymentOptions, samePaymentOption, type PaymentOption } from "@phala/pay";
import type { Appearance } from "@phala/pay-react";
import { CircleAlert } from "lucide-react";
import { useState } from "react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";
import type { Account, CreatedQuote, DepositAddressResponse, Network } from "./api.js";
import { DEMO_TESTNET } from "./content/site.js";
import { TOUCH } from "./common.js";
import { QueryState, type QueryView } from "./queryView.js";
import { DepositAddressPanel } from "./DepositAddressPanel.js";
import { atomicAmount, dollars } from "./format.js";
import { TestTokens, type Need } from "./Funding.js";
import { PaymentOptions } from "./PaymentOptions.js";
import { QuotePayment } from "./QuotePayment.js";

export type Method = "quote" | "address";

const METHODS: { id: Method; label: string }[] = [
  { id: "quote", label: "Exact amount" },
  { id: "address", label: "Deposit address" },
];

/**
 * The customer's view: a made-up cloud provider's billing page (Acme Cloud), with Phala Pay inside.
 * Only customer-facing UI belongs here; what the backend sees is in ./Backend.
 */
export function Product({
  account: accountView,
  networks: networksView,
  method,
  onMethodChange,
  session,
  onQuote,
  onCheckoutStart,
  checkoutStarted,
  onNewTopUp,
  onCredited,
  address,
  onAddress,
  appearance,
}: {
  account: QueryView<Account>;
  networks: QueryView<Network[]>;
  method: Method;
  onMethodChange: (method: Method) => void;
  session: CreatedQuote | null;
  onQuote: (created: CreatedQuote) => void;
  onCheckoutStart: () => void;
  checkoutStarted: boolean;
  onNewTopUp: () => void;
  onCredited: () => void;
  address: DepositAddressResponse | null;
  onAddress: (created: DepositAddressResponse) => void;
  appearance: Appearance;
}) {
  const account = accountView.data ?? null;
  const networks = networksView.data;
  // The token on its network the customer pays with, for either method: the first offered until
  // they choose.
  const options = networks === undefined ? [] : paymentOptions(networks);
  const [choice, setChoice] = useState<PaymentOption | null>(null);
  const option = options.find((each) => samePaymentOption(each, choice)) ?? options[0];
  // For the deposit address, exactly what they chose: never another network or token in its place.
  const sendWith = choice === null ? option : options.find((each) => samePaymentOption(each, choice));
  const network = option?.network;
  const asset = option?.token;
  // The amount to send to the deposit address from the wallet, in the chosen token.
  const [sendAmount, setSendAmount] = useState("25");
  // The payment at hand, which the test token mint covers: the quote's, or the amount to send.
  let need: Need | null = null;
  if (method === "quote" && session !== null && session.chain_id === network?.chain_id) {
    need = { asset: session.asset, atomic: BigInt(session.amount_atomic) };
  } else if (method === "address" && address !== null && asset !== undefined) {
    const atomic = atomicAmount(sendAmount, asset.decimals);
    need = atomic === null ? null : { asset: asset.asset, atomic };
  }
  // Until the account loads, or while it cannot, nothing can be paid for.
  const unavailable = account === null && accountView.error !== null;
  const choose = (chosen: PaymentOption) => setChoice({ chain_id: chosen.chain_id, asset: chosen.asset });
  const picker = <PaymentOptions networks={networksView} options={options} option={option} onChange={choose} appearance={appearance} />;
  return (
    <Card role="region" aria-labelledby="product-title" className="flex-1 rounded-xl shadow-frame">
      {/* Whose page this is over the merchant's name, and the balance the payment moves, its label
          beside it. */}
      <CardHeader className="items-center rounded-t-xl bg-muted/40">
        <div className="min-w-0">
          <CardTitle id="product-title">Customer view</CardTitle>
          <CardDescription className="mt-1">Acme Cloud · Billing</CardDescription>
        </div>
        {/* The label over the figure, both to the card's right edge in a box as wide as most
            balances, so a figure that grows moves nothing. */}
        <div className="min-w-28 text-right">
          <p id="balance-title" className="mono-label text-muted-foreground">
            Balance
          </p>
          <div
            className="text-2xl font-semibold tracking-tight tabular-nums"
            aria-live="polite"
            aria-labelledby="balance-title"
            data-testid="balance"
          >
            {/* While the account loads, a new visitor's balance's size ($0.00). */}
            {account !== null ? dollars(account.balance) : unavailable ? "—" : <Skeleton className="ml-auto h-8 w-16" />}
          </div>
        </div>
      </CardHeader>
      {/* The content takes the card's spare height, so the test tokens stay at its foot. */}
      <CardContent className="flex flex-1 flex-col gap-4">
        {accountView.data !== undefined && <QueryState view={accountView} />}
        {unavailable ? (
          <Alert variant="destructive">
            <CircleAlert aria-hidden="true" />
            <AlertTitle>Can't load your account</AlertTitle>
            <AlertDescription>{accountView.error}</AlertDescription>
          </Alert>
        ) : (
          <section aria-labelledby="pay-title" className="flex flex-1 flex-col">
            <h4 id="pay-title" className="sr-only">
              Add credits
            </h4>
            <Tabs value={method} className="flex-1" onValueChange={(value) => onMethodChange(value === "address" ? "address" : "quote")}>
              <TabsList aria-label="Payment method" className="w-full">
                {/* Under 384px, labels padded 4px rather than 8px, so both fit the pill. */}
                {METHODS.map(({ id, label }) => (
                  <TabsTrigger key={id} value={id} className="max-[24rem]:group-data-[variant=default]/tabs-list:px-1">
                    {label}
                  </TabsTrigger>
                ))}
              </TabsList>
              {/* Kept mounted, as the address's tab is, so that a quote being paid survives a look at
                  the other method. */}
              <TabsContent value="quote" forceMount hidden={method !== "quote"} className="flex flex-col pt-6">
                <QuotePayment
                  account={account}
                  networks={networksView}
                  options={options}
                  option={option}
                  onOptionChange={choose}
                  session={session}
                  appearance={appearance}
                  onQuote={onQuote}
                  onCheckoutStart={onCheckoutStart}
                  checkoutStarted={checkoutStarted}
                  onCredited={onCredited}
                  onNewTopUp={onNewTopUp}
                />
              </TabsContent>
              <TabsContent value="address" forceMount hidden={method !== "address"} className="pt-6">
                {account === null ? (
                  <CheckoutSkeleton />
                ) : (
                  <DepositAddressPanel
                    account={account}
                    picker={picker}
                    choice={choice ?? option ?? null}
                    onChoiceChange={choose}
                    network={sendWith?.network}
                    asset={sendWith?.token}
                    appearance={appearance}
                    created={address}
                    onCreated={onAddress}
                    onCheckoutStart={onCheckoutStart}
                    sendAmount={sendAmount}
                    onSendAmountChange={setSendAmount}
                  />
                )}
              </TabsContent>
            </Tabs>
          </section>
        )}
      </CardContent>
      {network?.testnet === true && (
        <CardFooter>
          <TestTokens key={network.chain_id} network={network} need={need} />
        </CardFooter>
      )}
      {/* While the networks load (and as the page is prerendered), on the demo's testnets, the test
          tokens' row keeps its place: its first button, so the card does not grow when they arrive. */}
      {network === undefined && networksView.error === null && DEMO_TESTNET && (
        <CardFooter aria-hidden="true">
          <Skeleton className={cn("h-8 w-full sm:w-48", TOUCH)} />
        </CardFooter>
      )}
    </Card>
  );
}

function CheckoutSkeleton() {
  return (
    <div className="flex flex-col gap-3" aria-hidden="true">
      <Skeleton className="h-7 w-40" />
      <Skeleton className="h-4 w-56" />
      <Skeleton className="h-11 w-full" />
      <Skeleton className="h-11 w-full" />
    </div>
  );
}
