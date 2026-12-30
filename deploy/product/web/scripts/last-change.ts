import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { REPO_ROOT } from "./markdown.ts";

const run = promisify(execFile);
const git = async (...args: string[]) =>
  (await run("git", args, { cwd: REPO_ROOT, env: { ...process.env, TZ: "UTC", GIT_TERMINAL_PROMPT: "0" } })).stdout.trim();

/**
 * The whole history of the checked-out commit. CI and Cloudflare clone only the newest commit, which
 * would then seem to have changed every file; the rest is fetched without the files' contents.
 */
async function fullHistory(): Promise<void> {
  if (await git("rev-parse", "--is-shallow-repository") === "true") {
    await git("fetch", "--quiet", "--unshallow", "--no-tags", "--filter=blob:none", "origin");
  }
}

let history: Promise<void> | undefined;

/**
 * The date (UTC) of the last commit that changed `file`, for the sitemap and the page's structured
 * data. Null where git cannot tell: the page then states no date, rather than a wrong one.
 */
export async function lastChange(file: string): Promise<string | null> {
  try {
    await (history ??= fullHistory());
    const date = await git("log", "-1", "--date=short-local", "--format=%cd", "--", file);
    return date === "" ? null : date;
  } catch (error) {
    console.warn(`No date of the last change of ${file}:`, error instanceof Error ? error.message : error);
    return null;
  }
}
