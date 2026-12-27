import { Check, Cpu } from "lucide-react";
import { Money, Scene, Short } from "./parts.js";

const CHECKS = [
  { name: "App", value: "0x3f9a…d1c7" },
  { name: "Code", value: "sha256:81be…40f2" },
  { name: "Webhook key", value: "whpk_Yk3…9Q=" },
];

/** The confidential VM around the service, and what its attestation lets a merchant compare. */
export function AttestationScene() {
  return (
    <Scene label="Example. The service runs inside an Intel TDX confidential VM. Its attestation is compared with the values you expect: the app, the code, and the webhook key all match.">
      <div className="rounded-xl border bg-card text-sm shadow-frame">
        <div className="p-4 sm:p-5">
          <div className="rounded-lg border border-dashed border-brand-ink p-4">
            <span className="flex items-center gap-2 text-muted-foreground"><Cpu strokeWidth={1.75} className="size-4 text-brand-ink" /> Intel TDX confidential VM</span>
            <span className="mt-3 flex h-12 items-center gap-3 rounded-md bg-muted px-4 font-medium"><Money /> Phala Pay</span>
          </div>
        </div>
        <div className="divide-y border-t px-4 sm:px-5">
          {CHECKS.map(({ name, value }) => (
            <div key={name} className="flex h-12 items-center gap-3">
              <span className="flex-1 text-muted-foreground">{name}</span>
              <Short>{value}</Short>
              <Check aria-hidden="true" strokeWidth={2.5} className="size-4 text-success" />
            </div>
          ))}
        </div>
      </div>
    </Scene>
  );
}
