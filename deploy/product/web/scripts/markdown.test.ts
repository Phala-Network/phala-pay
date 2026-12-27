import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import test from "node:test";
import { REPO_ROOT, renderDoc } from "./markdown.ts";

await test("every named anchor of the integration guide is on its page, so old links keep working", async () => {
  const file = "docs/integration.md";
  const source = await readFile(resolve(REPO_ROOT, file), "utf8");
  const anchors = [...source.matchAll(/<a id="([^"]+)">/g)].map(([, id]) => id);
  const { html } = await renderDoc(file);
  assert.ok(anchors.includes("16-treasuries"));
  assert.deepEqual(anchors.filter((id) => !html.includes(`id="${id}"`)), []);
});
