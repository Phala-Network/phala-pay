import { Check, Copy } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { AGENT_PROMPT } from "./content/agent-guide.js";
import { ICON } from "./siteParts.js";

const LABELS = { idle: "Onboard your agent", copied: "Paste to your agent", failed: "Try again" };
type State = keyof typeof LABELS;

/**
 * Copies the line that sets up the visitor's own coding agent (Claude Code, Codex, Cursor) to add
 * Phala Pay to their project. Where the browser refuses the clipboard, the line is shown to copy by
 * hand, over what is below, so nothing moves. It works with script only, and is absent without it.
 */
export function OnboardAgent() {
  const [state, setState] = useState<State>("idle");
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const errorId = useId();
  useEffect(() => () => clearTimeout(timer.current), []);

  const copy = async () => {
    clearTimeout(timer.current);
    try {
      await navigator.clipboard.writeText(AGENT_PROMPT);
      setState("copied");
      timer.current = setTimeout(() => setState("idle"), 3000);
    } catch {
      setState("failed");
    }
  };
  const Icon = state === "copied" ? Check : Copy;

  return (
    <div className="relative noscript:hidden">
      <Button type="button" size="lg" variant="secondary" onClick={() => void copy()} aria-describedby={state === "failed" ? errorId : undefined}>
        <span aria-hidden="true" className="flex gap-1.5">
          {["claude-code-icon", "openai-icon", "cursor-icon"].map((icon) => <span key={icon} className={cn(icon, "size-4 bg-current")} />)}
        </span>
        {/* The labels share one cell, as wide as the longest, so the button keeps its width. */}
        <span className="grid">
          {(Object.keys(LABELS) as State[]).map((key) => (
            <span key={key} aria-hidden={key !== state} className={cn("col-start-1 row-start-1", key !== state && "invisible")}>{LABELS[key]}</span>
          ))}
        </span>
        <Icon {...ICON} />
      </Button>
      <span aria-live="polite" className="sr-only">{state === "copied" ? "Copied. Paste it to your agent." : ""}</span>
      {state === "failed" && (
        <div id={errorId} role="alert" className="absolute top-full left-0 z-10 mt-2 w-80 max-w-[calc(100vw-2*var(--spacing-gutter))] border border-border-strong bg-background p-4 text-sm">
          <p className="font-medium">The browser did not allow copying.</p>
          <p className="mt-1 text-muted-foreground">Copy this line to your agent:</p>
          <p className="mt-2 [overflow-wrap:anywhere] select-all">{AGENT_PROMPT}</p>
        </div>
      )}
    </div>
  );
}
