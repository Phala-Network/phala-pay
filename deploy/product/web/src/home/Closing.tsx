import type { ReactNode } from "react";
import { CopyButton } from "@/components/ui/copy-button";
import { CodeWindow } from "@/components/code";
import { cn } from "@/lib/utils";
import { CLOSING_LEAD, CLOSING_TAIL, CLOSING_TITLE, DEPLOY_COMMAND, STEPS } from "../content/site.js";
import { useHydrated } from "../islands.js";
import { GRID, LEFT, RIGHT } from "../layout.js";
import { CONTAINER, GetStartedButton, Intro, LINKS, SECTION, Steps, TEXT_LINK } from "../siteParts.js";
import { divided } from "../text.js";

/** The close: the call to deploy beside the one command that does, over the five steps to live payments. */
export function Closing({ command, onboard }: { command: ReactNode; onboard: ReactNode }) {
  return (
    <section aria-labelledby="closing-title">
      <div className={cn(CONTAINER, SECTION)}>
        <div data-layout="split" data-align="start" className={cn(GRID, "gap-y-12 lg:items-start")}>
          <div data-column="left" className={LEFT}>
            <Intro id="closing-title" title={CLOSING_TITLE} tail={CLOSING_TAIL} lead={CLOSING_LEAD} />
            <div className="mt-8 flex flex-wrap gap-3">
              <GetStartedButton />
              {onboard}
            </div>
          </div>
          <div data-column="right" className={RIGHT}>{command}</div>
        </div>
        <Steps items={STEPS} className="xl:grid-cols-5" />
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
      footer={<p>
        Deploys the latest release. To verify the release’s provenance first, follow
        the <a className={TEXT_LINK} href={LINKS.deploy}><span className="whitespace-nowrap">high-assurance</span> path</a>.
      </p>}
      header={<>
      <span className="text-sm text-muted-foreground">Terminal</span>
      {hydrated
        ? <CopyButton value={DEPLOY_COMMAND} label="Copy the deploy command" className="ml-auto" />
        : <span aria-hidden="true" className="ml-auto size-8" />}
    </>}>
      {/* Its URL breaking where it divides where the line is short. */}
      <pre className="px-4 py-4 font-mono text-mono whitespace-pre-wrap sm:px-5 [overflow-wrap:anywhere]">
        <code><span aria-hidden="true" className="text-muted-foreground select-none">$ </span>{divided(DEPLOY_COMMAND)}</code>
      </pre>
    </CodeWindow>
  );
}
