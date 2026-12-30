import assert from "node:assert/strict";
import test from "node:test";
import { smartQuotes, splitIdentifier, splitUnits } from "../src/lib/typesetting.ts";

const units = (text: string) => splitUnits(text).filter((_, index) => index % 2 === 1);

await test("product names, names that end in a number, and numbers with their units are kept whole", () => {
  assert.deepEqual(units("~7 s on Base; the five-minute scan; free (Apache-2.0)."), ["~7 s", "Apache-2.0"]);
  assert.deepEqual(units("Phala Pay holds no key; @phala/pay-react pays 80 PHA, $1.00 USDC, ~15 min."), ["Phala Pay", "@phala/pay-react", "80 PHA", "$1.00 USDC", "~15 min"]);
});

await test("words, hyphenated ones, and numbers without a unit still break", () => {
  assert.deepEqual(units("About 30 seconds on 2 chains, a self-hosted five-minute scan"), ["30 seconds"]);
  assert.deepEqual(splitUnits("plain text").join(""), "plain text");
});

await test("an identifier or a URL divides after its separators, and only there", () => {
  assert.deepEqual(splitIdentifier("payment_settings_unconfirmed"), ["payment_", "settings_", "unconfirmed"]);
  assert.deepEqual(splitIdentifier("https://pay.phala.com/v1/quotes?id=1"), ["https://", "pay.", "phala.", "com/", "v1/", "quotes?", "id=", "1"]);
});

await test("rendered markdown keeps units and short identifiers whole, and breaks long ones only where they divide", async () => {
  const { renderFragment } = await import("./markdown.ts");
  const html = await renderFragment(
    "A five-minute scan at ~7 s by Phala Pay; set `topup_admin`, `payment_settings_unconfirmed`, or `quote.payment_settings.unconfirmed_threshold`, an operator-supplement entry.\n\n### `refund_attachment_limit_exceeded`\n",
    "docs/integration.md",
  );
  for (const unit of ["~7 s", "Phala Pay", "topup_admin"]) {
    assert.ok(html.includes(`<span class="unbroken">${unit}</span>`), `${unit} kept whole`);
  }
  // Longer than a narrow column holds: it may break, at its hyphen or after its separators only.
  assert.ok(!html.includes(`<span class="unbroken">operator-supplement</span>`));
  // Inline code of up to 32 characters is kept whole as one (src/index.css, `code-whole`).
  assert.ok(html.includes(`<span class="code-whole"><span class="unbroken">payment_</span><wbr><span class="unbroken">settings_</span><wbr><span class="unbroken">unconfirmed</span></span>`));
  assert.ok(html.includes(`<span class="unbroken">quote.</span><wbr><span class="unbroken">payment_</span><wbr><span class="unbroken">settings.</span><wbr>`));
  // In a heading, an identifier divides even when short enough to keep whole elsewhere.
  assert.ok(html.includes(`refund_</span><wbr>`));
});

await test("a separator stays on the line of the item before it", async () => {
  const { renderFragment } = await import("./markdown.ts");
  const html = await renderFragment("[Test](#test) ·\n[Operate](#operate) · [Sweep](#sweep)", "docs/integration.md");
  assert.equal(html.match(/<\/a>\u00a0·\s/g)?.length, 2, html);
});

await test("quotes and apostrophes are typographic in text, and as written in code", async () => {
  assert.equal(smartQuotes(`"It's a merchant's" ('so')`), "“It’s a merchant’s” (‘so’)");
  const { renderFragment } = await import("./markdown.ts");
  const html = await renderFragment("Set `mode`'s value, \"`it's`\", or *\"none\"*.", "docs/integration.md");
  for (const text of ["’s value, “", ">it's<", "”, or\u00a0<em>“none”</em>."]) assert.ok(html.includes(text), `${text} in ${html}`);
});
