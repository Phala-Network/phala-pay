import type { Appearance } from "@phala/pay-react";
import { QueryClientProvider, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import type { CreatedQuote, DepositAddressResponse, Selection } from "./api.js";
import { Backend } from "./Backend.js";
import { queryView } from "./queryView.js";
import { GRID, LEFT, RIGHT } from "./layout.js";
import { cn } from "@/lib/utils";
import { Product, type Method } from "./Product.js";
import { queryClient, keys, useAccount, useDepositAddress, useNetworks, useTimeline } from "./queries.js";
import { useTheme } from "./theme.js";

export default function Demo() {
  return <QueryClientProvider client={queryClient}><DemoContent /></QueryClientProvider>;
}

function DemoContent() {
  // Inside the island's boundary: the prerendered panels take the light theme (the server cannot know
  // the visitor's), and so does the first render that hydrates them; then the page's theme.
  const [theme] = useTheme();
  const queryClient = useQueryClient();
  const account = useAccount();
  const networks = useNetworks();
  const [method, setMethod] = useState<Method>("quote");
  const [session, setSession] = useState<CreatedQuote | null>(null);
  const [checkoutStarted, setCheckoutStarted] = useState(false);
  const [selected, setSelected] = useState<Selection | null>(null);
  const timeline = useTimeline(selected);
  // The deposit address as created, with the client secret the product's UI needs; the backend
  // follows it as the product reads it (its payments).
  const [address, setAddress] = useState<DepositAddressResponse | null>(null);
  const current = useDepositAddress(address !== null);
  const views = {
    account: queryView(account, "Account is"),
    networks: queryView(networks, "Networks are"),
    timeline: queryView(timeline, "Timeline is"),
    address: queryView(current, "Deposit address is"),
  };

  // Server-side settlement moves the balance and address view without a customer mutation.
  const observedTimeline = useRef<{ key: string; signature: string } | null>(null);
  useEffect(() => {
    if (selected === null || timeline.data === undefined) {
      observedTimeline.current = null;
      return;
    }
    const deposit = timeline.data.deposit;
    const signature = JSON.stringify([
      deposit?.status,
      deposit?.swept,
      deposit?.final,
      deposit?.amount_refunded_atomic,
      [...timeline.data.refunds].sort((left, right) => left.id.localeCompare(right.id))
        .map((refund) => [refund.id, refund.status]),
      // Each webhook the product receives may move its ledger after the service's state did.
      timeline.data.events.map((event) => event.id),
    ]);
    const key = `${selected.kind}:${selected.id}`;
    const previous = observedTimeline.current;
    observedTimeline.current = { key, signature };
    if (previous === null || previous.key !== key || previous.signature === signature) {
      return;
    }
    void queryClient.invalidateQueries({ queryKey: keys.account });
    void queryClient.invalidateQueries({ queryKey: keys.depositAddress });
  }, [selected, timeline.data, queryClient]);

  // A new payment to the deposit address is followed as it arrives, as a quote is once created.
  const seenPayments = useRef<Set<string> | null>(null);
  useEffect(() => {
    if (current.data === undefined) {
      return;
    }
    const payments = current.data.deposit_address.payments.map((payment) => payment.deposit);
    const seen = seenPayments.current;
    const arrived = seen === null ? undefined : payments.find((deposit) => !seen.has(deposit));
    seenPayments.current = new Set(payments);
    if (arrived !== undefined) {
      setSelected({ kind: "deposit", id: arrived });
    }
  }, [current.data]);

  // The SDK's components take the page's theme tokens (src/index.css), their primary action the
  // page's one primary.
  const appearance: Appearance = {
    theme,
  };

  return (
    <>
      {/* Two sibling cards on the page's grid, the customer's view and (beside it from lg) what the
          backend sees: product windows of one height, the shorter one's tab panel taking the rest.
          From sm, each layout keeps the height of the demo's tallest state (src/index.css), so
          nothing on the page moves as a payment goes through. */}
      <div data-layout="split" className={cn(GRID, "gap-y-6 lg:items-stretch", checkoutStarted && "sm:min-h-demo-view-sm lg:min-h-demo-lg xl:min-h-demo-xl")}>
        <div data-column="left" className={cn(LEFT, "flex flex-col lg:min-h-0", checkoutStarted && "sm:min-h-demo-view-sm")}>
          <Product
            account={views.account}
            networks={views.networks}
            method={method}
            onMethodChange={setMethod}
            session={session}
            onQuote={(created) => {
              setSession(created);
              setSelected({ kind: "quote", id: created.quote });
            }}
            onCheckoutStart={() => setCheckoutStarted(true)}
            checkoutStarted={checkoutStarted}
            onNewTopUp={() => { setSession(null); setCheckoutStarted(false); }}
            onCredited={() => void queryClient.invalidateQueries({ queryKey: keys.account })}
            address={address}
            onAddress={setAddress}
            appearance={appearance}
          />
        </div>
        <div data-column="right" className={cn(RIGHT, "flex flex-col")}>
          <Backend
            account={views.account}
            selected={selected}
            timeline={views.timeline}
            address={views.address}
            networks={views.networks}
            onSelect={setSelected}
          />
        </div>
      </div>
    </>
  );
}
