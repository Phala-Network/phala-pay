import { ExternalLink } from "lucide-react";
import type { ReactNode } from "react";
import { Hash } from "@/components/ui/hash";
import { StatusBadge } from "@/components/ui/status-badge";
import { cn } from "@/lib/utils";
import type { Network } from "./api.js";
import { DataList, LINK, LearnMore } from "./common.js";
import { useTrust } from "./queries.js";
import { QueryState, queryView, type QueryView } from "./queryView.js";
import { unbroken } from "./text.js";

/**
 * Why the merchant can trust the service, a row each: its attestation, the application's identity
 * (from the TLS certificate's evidence quote), and its custody; then where to verify it.
 */
export function TrustDetails({ networks: networksView }: {
  networks: QueryView<Network[]>;
}) {
  const trustView = queryView(useTrust(), "Trust information is");
  const trust = trustView.data;
  const networks = networksView.data;
  const attestation = trust?.attestation;
  const evidence = trust?.tls_evidence;
  return (
    <div className="flex flex-col gap-3">
      <DataList className="divide-y border-y">
        <TrustItem title="Attestation">
          {attestation === undefined ? (
            trustView.error !== null ? (
              <QueryState view={trustView} />
            ) : (
              <p className="text-muted-foreground" role="status">
                Loading…
              </p>
            )
          ) : attestation.binding_verified ? (
            <div className="flex flex-col gap-1 text-pretty text-muted-foreground">
              <p>
                <StatusBadge tone="success" className="mr-2 align-middle">Attestation verified</StatusBadge>
                Verified for a fresh nonce.{" "}
                <LearnMore anchor="53-pin-your-accounts-webhook-keys" topic="pinning the webhook key" />
              </p>
              <p className="text-balance">
                It binds the key that signs every webhook: <Hash value={attestation.webhook_public_key ?? ""} />
              </p>
            </div>
          ) : (
            <p className="text-muted-foreground">
              <StatusBadge tone="danger" className="mr-2 align-middle">Not verified</StatusBadge>
              The attestation did not bind its keys.
            </p>
          )}
        </TrustItem>
        {evidence == null ? (
          <TrustItem title="Application">
            <p className="text-muted-foreground">TLS evidence unavailable.</p>
          </TrustItem>
        ) : (
          <>
            <TrustItem title="App id">
              <Hash value={evidence.app_id} copyLabel="Copy app id" />
            </TrustItem>
            {evidence.compose_hash !== undefined && (
              <TrustItem title="Compose hash">
                <Hash value={evidence.compose_hash} copyLabel="Copy compose hash" />
              </TrustItem>
            )}
          </>
        )}
        <TrustItem title="Custody">
          <p className="text-pretty">
            {unbroken("Every address pays only the merchant's treasury; Phala Pay holds no funds.")}
            {networksView.error === null && networks !== undefined && (
              <span className="text-muted-foreground"> On {networks.map((each) => each.name).join(" and ")}.</span>
            )}
          </p>
          <QueryState view={networksView} />
        </TrustItem>
      </DataList>
      {trustView.data !== undefined && <QueryState view={trustView} />}
      {trust !== undefined && (
        <div className="flex flex-wrap gap-x-6">
          <TrustLink href={trust.verify_docs}>Attestation guide</TrustLink>
          <TrustLink href={trust.dstack_verifier}>dstack verifier</TrustLink>
        </div>
      )}
    </div>
  );
}

/** A row: its name beside its value (above it on a phone). */
function TrustItem({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="grid gap-x-4 gap-y-1 py-3 sm:grid-cols-[7rem_minmax(0,1fr)]">
      <dt className="font-medium">{title}</dt>
      <dd className="flex min-w-0 flex-col items-start gap-1">{children}</dd>
    </div>
  );
}

/** A documentation link, off the page, as tall as a touch target. */
function TrustLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a className={cn(LINK, "inline-flex min-h-11 items-center gap-1.5 text-sm")} href={href} target="_blank" rel="noreferrer">
      {children}
      <ExternalLink className="size-3.5 text-muted-foreground" aria-hidden="true" />
    </a>
  );
}
