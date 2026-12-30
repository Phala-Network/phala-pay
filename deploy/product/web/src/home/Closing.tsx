import type { ReactNode } from "react";
import { CopyButton } from "@/components/ui/copy-button";
import { CodeWindow } from "@/components/code";
import { cn } from "@/lib/utils";
import { CLOSING_LEAD, CLOSING_TAIL, CLOSING_TITLE, DEPLOY_COMMAND, STEPS } from "../content/site.js";
import { useHydrated } from "../islands.js";
import { GRID, LEFT, RIGHT } from "../layout.js";
import { CELLS, CONTAINER, CONTENT_GAP, GetStartedButton, Intro, LINKS, SECTION, TEXT_LINK } from "../siteParts.js";
import { divided } from "../text.js";

/** The close: the call to deploy beside the one command that does, over the five steps to live payments. */
export function Closing({ command, onboard }: { command: ReactNode; onboard: ReactNode }) {
  return (
    <section aria-labelledby="closing-title">
      <div className={cn(CONTAINER, SECTION)}>
        <div data-layout="split" data-align="center" className={cn(GRID, "gap-y-12 lg:items-center")}>
          <div data-column="left" className={LEFT}>
            <Intro id="closing-title" title={CLOSING_TITLE} tail={CLOSING_TAIL} lead={CLOSING_LEAD} />
            <div className="mt-9 flex flex-wrap gap-3">
              <GetStartedButton />
              {onboard}
            </div>
          </div>
          <div data-column="right" className={RIGHT}>{command}</div>
        </div>
        <ol className={cn(CELLS, CONTENT_GAP, "lg:grid-cols-5")}>
          {STEPS.map(({ title, href }, index) => (
            <li key={href}>
              <a href={href} className="flex h-full gap-3 p-5 font-medium transition-colors hover:bg-muted lg:flex-col lg:gap-2 lg:p-6">
                <span className="text-muted-foreground tabular-nums">{index + 1}</span>{title}
              </a>
            </li>
          ))}
        </ol>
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
        the <a className={cn(TEXT_LINK, "whitespace-nowrap")} href={LINKS.deploy}>high-assurance path</a>.
      </p>}
      header={<>
      <span className="text-sm text-muted-foreground">Terminal</span>
      {hydrated
        ? <CopyButton value={DEPLOY_COMMAND} label="Copy the deploy command" className="ml-auto" />
        : <span aria-hidden="true" className="ml-auto size-8" />}
    </>}>
      {/* Its lines balanced, the URL breaking where it divides where the line is short. */}
      <pre className="px-5 py-4 font-mono text-mono whitespace-pre-wrap text-balance [overflow-wrap:anywhere]">
        <code><span aria-hidden="true" className="text-muted-foreground select-none">$ </span>{divided(DEPLOY_COMMAND)}</code>
      </pre>
    </CodeWindow>
  );
}
