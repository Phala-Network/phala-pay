import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { CopyButton } from "@/components/ui/copy-button";
import { CodeWindow } from "@/components/code";
import { cn } from "@/lib/utils";
import { CLOSING_LEAD, CLOSING_TAIL, CLOSING_TITLE, DEPLOY_COMMAND } from "../content/site.js";
import { useHydrated } from "../islands.js";
import { GRID, LEFT, RIGHT } from "../layout.js";
import { CONTAINER, DARK_SECTION, DeployButton, Intro, LINKS, SECTION, TEXT_LINK } from "../siteParts.js";
import { divided } from "../text.js";

/** The close: the call to deploy in the brand's colour, beside the one command that does. */
export function Closing({ command }: { command: ReactNode }) {
  return (
    <section aria-labelledby="closing-title" className={DARK_SECTION}>
      <div data-layout="split" data-align="center" className={cn(CONTAINER, SECTION, GRID, "gap-y-12 lg:items-center")}>
        <div data-column="left" className={LEFT}>
          <Intro id="closing-title" title={CLOSING_TITLE} tail={CLOSING_TAIL} lead={CLOSING_LEAD} />
          <div className="mt-9 flex flex-col gap-3 sm:flex-row">
            <DeployButton variant="brand" />
            <Button asChild size="lg" variant="secondary"><a href={LINKS.repo}>View on GitHub</a></Button>
          </div>
        </div>
        <div data-column="right" className={RIGHT}>{command}</div>
      </div>
    </section>
  );
}

/**
 * The one-command deploy in a terminal window, an island for its copy button. The command wraps
 * rather than scrolling: every character stays in view on a phone.
 */
export function DeployCommand() {
  const hydrated = useHydrated();
  return (
    <CodeWindow
      // Two lines of a length, so the link never sits alone on a short last line.
      footer={<p className="text-balance">
        Deploys the latest release. To verify the release's provenance first, follow
        the <a className={cn(TEXT_LINK, "whitespace-nowrap text-code-foreground decoration-code-foreground/40 hover:decoration-code-foreground")} href={LINKS.deploy}>high-assurance path</a>.
      </p>}
      header={<>
      <span className="text-sm text-code-muted">Terminal</span>
      {hydrated
        ? <CopyButton value={DEPLOY_COMMAND} label="Copy the deploy command" className="ml-auto text-code-muted hover:bg-white/10 hover:text-code-foreground" />
        : <span aria-hidden="true" className="ml-auto size-8" />}
    </>}>
      {/* Its lines balanced, the URL breaking where it divides where the line is short. */}
      <pre className="px-5 py-4 font-mono text-mono whitespace-pre-wrap text-balance text-code-foreground [overflow-wrap:anywhere]">
        <code><span aria-hidden="true" className="text-code-muted select-none">$ </span>{divided(DEPLOY_COMMAND)}</code>
      </pre>
    </CodeWindow>
  );
}
