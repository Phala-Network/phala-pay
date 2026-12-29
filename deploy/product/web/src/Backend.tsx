import { ShieldCheck, Undo2, Webhook } from "lucide-react";
import { useId, useState } from "react";
import { CARD_INSET, Card, CardHeader, CardTitle } from "@/components/ui/card";
import { Hash } from "@/components/ui/hash";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";
import type { Account, DepositAddressResponse, Network, Selection, Timeline } from "./api.js";
import { EmptyState, TOUCH } from "./common.js";
import { Refunds } from "./Refunds.js";
import { Sweeps } from "./Sweeps.js";
import { useTrust } from "./queries.js";
import { QueryState, type QueryView } from "./queryView.js";
import { EventStream, EventsLog, LedgerPanel, Requests } from "./Timeline.js";
import { CreditsTab } from "./Credits.js";
import { TrustDetails } from "./Trust.js";

/**
 * What the merchant's backend sees while its customer pays: the payment's live steps, then its
 * payments, refunds, sweeps, API requests, and the service's attestation. A card beside the
 * customer's view, in the page's flow at its natural height.
 */
export function Backend({
  account: accountView,
  selected,
  timeline: timelineView,
  address: addressView,
  networks: networksView,
  onSelect,
}: {
  account: QueryView<Account>;
  selected: Selection | null;
  timeline: QueryView<Timeline>;
  address: QueryView<DepositAddressResponse>;
  networks: QueryView<Network[]>;
  onSelect: (selection: Selection) => void;
}) {
  const account = accountView.data ?? null;
  const timeline = timelineView.data ?? null;
  const networks = networksView.data;
  const live = timelineView.error === null && (timeline?.steps.some((step) => step.state === "current") ?? selected !== null);
  const order = timeline?.quote?.metadata["order_id"];
  const deposit = timeline?.deposit ?? null;
  const status = selected === null ? "Idle" : timelineView.error !== null ? "Unavailable" : live ? "Live" : "Done";
  const tabsId = useId();
  const [tab, setTab] = useState("credits");
  // The attestation as far as it is known: read from the cache, never fetched from here.
  const verified = useTrust({ fetch: false }).data?.attestation.binding_verified === true;
  const openTab = (value: string) => {
    setTab(value);
    // The chosen tab scrolled into view in its row, where the row scrolls (below 360px).
    requestAnimationFrame(() =>
      document.getElementById(tabsId)?.querySelector('[data-state="active"]')?.scrollIntoView({ block: "nearest", inline: "nearest" }));
  };
  return (
    <Card role="complementary" aria-label="Your backend" className="flex-1 rounded-xl shadow-frame">
      {/* The title and the stream's status, and under them the ids: where an id arrives, or grows,
          nothing before it moves. On a phone the rows sit apart, so the attestation chip's 44px
          target and the ids' copy buttons' do not meet. */}
      <CardHeader className="flex-col gap-y-1 rounded-t-xl bg-muted/40 max-sm:gap-y-3.5">
        <div className="flex w-full min-w-0 items-baseline gap-x-3">
          <CardTitle>Your backend</CardTitle>
          <p className="text-sm text-muted-foreground">
            <span
              className={cn(
                "mr-1.5 inline-block size-1.5 rounded-full align-middle",
                status === "Live" ? "bg-success" : status === "Unavailable" ? "bg-destructive" : "bg-muted-foreground",
              )}
              aria-hidden="true"
            />
            <span className="text-foreground" data-testid="stream-status">
              {status}
            </span>
          </p>
          {/* The strongest proof the demo has, on its surface: the service's attestation, its
              details on the Trust tab. Verified only once that tab has checked it. */}
          <button type="button" onClick={() => openTab("trust")} data-testid="attestation-chip"
            className={cn("ml-auto inline-flex h-7 shrink-0 items-center gap-1.5 self-center rounded-full border bg-card px-2.5 text-sm font-medium text-body-foreground shadow-card transition-colors hover:text-foreground", TOUCH)}>
            <ShieldCheck className={cn("size-3.5", verified ? "text-success" : "text-muted-foreground")} aria-hidden="true" />
            {/* On a phone the word is left to the icon's colour and to speech, so the row stays one line. */}
            Attestation{verified && <span className="max-[30rem]:sr-only"> verified</span>}
          </button>
        </div>
        {/* The ids' place from the start: as tall as a quote's two, unseen under what is shown, however
            they wrap at this width. */}
        <div className="grid w-full grid-cols-1 items-start text-sm *:col-start-1 *:row-start-1">
          <dl className={META} aria-hidden="true">
            <MetaItem label="Order" value={UNSEEN_ORDER} unseen />
            <MetaItem label="Quote" value={UNSEEN_QUOTE} unseen />
          </dl>
          <dl className={META}>
            {account !== null && selected === null && <MetaItem label="Workspace" value={account.account_id} testId="meta-workspace" />}
            {/* The workspace's line kept while the account loads (as the page is prerendered), so the
                panel under it does not move when it arrives. */}
            {account === null && selected === null && accountView.error === null && (
              <div aria-hidden="true" className="flex min-w-0 items-center gap-2">
                <dt className="text-muted-foreground">Workspace</dt>
                <dd className="min-w-0 font-mono text-mono"><Skeleton className="h-[1lh] w-64 max-w-full" /></dd>
              </div>
            )}
            {selected !== null && order !== undefined && <MetaItem label="Order" value={order} testId="meta-order" />}
            {/* Until a quote's order arrives, its place, so the quote's id does not move. */}
            {selected?.kind === "quote" && timeline === null && timelineView.error === null && (
              <MetaItem label="Order" value={UNSEEN_ORDER} unseen />
            )}
            {selected !== null && (
              <MetaItem label={selected.kind === "quote" ? "Quote" : "Deposit"} value={selected.id} testId="meta-selected" />
            )}
          </dl>
        </div>
      </CardHeader>
      {/* The stepper, one row high; opened steps add their details under it. */}
      <div className={cn("@container py-4", CARD_INSET)} aria-live="off">
        <EventStream timeline={timelineView} loading={selected?.id ?? null} />
        {timelineView.data !== undefined && <QueryState view={timelineView} />}
      </div>
      <Tabs value={tab} className="flex-1 gap-0 border-t" onValueChange={openTab}>
        <TabsList
          id={tabsId}
          variant="line"
          aria-label="Backend"
          // Five short names in one row, set closer on a phone, where they fit from 360px; narrower,
          // the row scrolls sideways (its tabs' focus rings drawn inside them, so none is cut). Its
          // tabs' labels on the card's inset (each trigger pads its label by 6px on a phone, 8px
          // from sm); under 384px the row's end gives up its inset to the fifth tab.
          className="h-auto w-full flex-nowrap justify-start gap-x-0 overflow-x-auto pr-1 pl-3.5 min-[24rem]:px-5.5 sm:gap-x-6 sm:px-8 2xl:px-10"
        >
          <Tab value="credits" count={account?.payments.length}>
            Credits
          </Tab>
          <Tab value="refunds" count={timeline?.refunds.length}>
            Refunds
          </Tab>
          <Tab value="sweeps">Sweeps</Tab>
          <Tab value="api" count={timeline === null ? undefined : timeline.api.length + timeline.events.length}>
            API
          </Tab>
          <Tab value="trust">Trust</Tab>
        </TabsList>
        <TabsContent value="credits" className={cn("flex flex-col gap-3 py-8", CARD_INSET)}>
          {addressView.data === undefined && <QueryState view={addressView} />}
          {accountView.error === null && (
            <CreditsTab account={account} selected={selected} address={addressView} networks={networks} onSelect={onSelect} />
          )}
          <QueryState view={accountView} />
        </TabsContent>
        <TabsContent value="refunds" className={cn("flex flex-col py-8", CARD_INSET)}>
          {timeline === null || deposit === null || account === null ? (
            <EmptyState icon={Undo2} title="No deposit to refund">
              A credited payment can be refunded from the treasury once final.
            </EmptyState>
          ) : (
            <div className="flex flex-col gap-6">
              {timeline.ledger !== null && <LedgerPanel ledger={timeline.ledger} />}
              <Refunds timeline={timeline} deposit={deposit} />
            </div>
          )}
        </TabsContent>
        <TabsContent value="sweeps" className={cn("flex flex-col py-8", CARD_INSET)}>
          <Sweeps ready={account !== null} />
        </TabsContent>
        <TabsContent value="api" className={cn("flex flex-col py-8", CARD_INSET)}>
          {timeline === null ? (
            <EmptyState icon={Webhook} title="No requests yet">
              The signed webhooks and the API calls of a payment show here.
            </EmptyState>
          ) : (
            <div className="flex flex-col gap-6">
              <EventsLog events={timeline.events} />
              <Requests exchanges={timeline.api} title="API requests" id="api-title" />
            </div>
          )}
        </TabsContent>
        <TabsContent value="trust" className={cn("py-8", CARD_INSET)}>
          <TrustDetails networks={networksView} />
        </TabsContent>
      </Tabs>
    </Card>
  );
}

/** The header's ids, side by side where they fit. */
const META = "flex flex-wrap items-center gap-x-5 gap-y-1";
/** Ids as long as the product's and the service's, for the place they take. */
const UNSEEN_ORDER = `order_${"0".repeat(12)}`;
const UNSEEN_QUOTE = `qt_${"0".repeat(32)}`;

/** A key and its value in the card's header, with a copy button; `unseen`, only its place. */
function MetaItem({ label, value, testId, unseen = false }: { label: string; value: string; testId?: string; unseen?: boolean }) {
  return (
    <div className={cn("flex items-center gap-2", unseen && "invisible")} aria-hidden={unseen || undefined}>
      <dt className="text-muted-foreground">{label}</dt>
      <dd data-testid={testId}>
        <Hash value={value} copyLabel={`Copy ${label.toLowerCase()} id`} />
      </dd>
    </div>
  );
}

/**
 * A tab, with its count as plain text once there is one, from sm: on a phone the five tabs fit the
 * row without them. The count sits in the gap after its tab, outside the layout,
 * so its arrival moves no tab; the gap holds two digits.
 */
function Tab({ value, count, children }: { value: string; count?: number | undefined; children: string }) {
  return (
    <TabsTrigger value={value} className="h-11 min-w-11 flex-none px-1.5 tabular-nums focus-visible:-outline-offset-2 sm:px-2">
      {children}
      {count !== undefined && count > 0 && <span className="absolute left-full -ml-1 max-sm:hidden forced-colors:text-[CanvasText]">({count})</span>}
    </TabsTrigger>
  );
}
