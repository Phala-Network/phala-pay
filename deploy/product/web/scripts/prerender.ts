import { createHash } from "node:crypto";
import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parse, type DefaultTreeAdapterMap } from "parse5";
import { THEME_SCRIPT } from "../src/content/theme-script.ts";
import sdkPackage from "../../../../sdk/js/package.json" with { type: "json" };
import { agentGuide } from "../src/content/agent-guide.ts";
import { compareMarkdown } from "../src/content/compare.ts";
import { DOCS, docPath } from "../src/content/docs.ts";
import { ALL_PAGES, ENTRIES, markdownPath, ROOT_MARKER, route } from "../src/content/template.ts";
import { docMarkdown, docSource } from "./markdown.ts";
import { pageMarkdown } from "./page-markdown.ts";
import { renderPage } from "./prerender-page.ts";
import { openapi, referenceMarkdown } from "./reference.ts";

const web = resolve(import.meta.dirname, "..");
const assets = resolve(web, ".cloudflare/output/v1/workers/default/assets");
const origin = "https://pay.phala.com";

type Node = DefaultTreeAdapterMap["node"];

/** Every style attribute's value in a page, as the browser reads it (entities decoded). */
function styleAttributes(node: Node): string[] {
  const own = "attrs" in node ? node.attrs.filter(({ name }) => name === "style").map(({ value }) => value) : [];
  const children = "childNodes" in node ? node.childNodes : [];
  const content = "content" in node ? [node.content] : [];
  return [...own, ...[...children, ...content].flatMap(styleAttributes)];
}

/**
 * A page's style attributes (Radix's, in the prerendered demo) apply only where the CSP's
 * style-src-attr (else its style-src) permits each value by its hash, with 'unsafe-hashes': one it
 * does not would be dropped, and the element left unstyled once hydrated.
 */
function checkStyleAttributes(file: string, html: string, stylePolicy: string[]) {
  for (const value of new Set(styleAttributes(parse(html)))) {
    const hash = `'sha256-${createHash("sha256").update(value).digest("base64")}'`;
    if (!stylePolicy.includes("'unsafe-hashes'") || !stylePolicy.includes(hash)) {
      throw new Error(`${file}: the CSP does not permit style="${value}" (${hash}, with 'unsafe-hashes', in style-src-attr)`);
    }
  }
}

/**
 * Each page's markdown names the page as its canonical URL, so search engines take the two for one
 * (developers.google.com/search/docs/crawling-indexing/consolidate-duplicate-urls).
 */
const canonicalLinks = () => ALL_PAGES.flatMap((page) => {
  const { path } = route(page);
  const markdown = markdownPath(page);
  return path === null || markdown === null ? [] : [`${markdown}\n  Link: <${origin}${path}>; rel="canonical"\n`];
});

/**
 * Appends the rules that depend on the build to public/_headers: the markdown's canonical links, and
 * a year's immutable caching for each built asset, by its exact path: a `/assets/*` rule would apply
 * to a missing file's 404 as well, which a browser would keep after the file arrives (a deployment
 * takes a while to reach every Cloudflare location).
 */
async function writeHeaders(headers: string) {
  const rules = (await readdir(resolve(assets, "assets"))).sort()
    .map((name) => `/assets/${name}\n  Cache-Control: public, max-age=31536000, immutable\n`);
  const all = `${headers.trimEnd()}\n\n${[...canonicalLinks(), ...rules].join("")}`;
  // Cloudflare's limit (developers.cloudflare.com/workers/static-assets/headers/).
  const count = all.split("\n").filter((line) => /^[^\s#]/.test(line)).length;
  if (count > 100) throw new Error(`_headers has ${count} rules; Cloudflare allows 100`);
  await writeFile(resolve(assets, "_headers"), all);
}

async function prerender() {
  // Mermaid embeds every Geist subset. For ASCII diagrams keep just the Latin
  // face in the published copy. Preserve all subsets for international labels.
  const diagrams = resolve(assets, "diagrams");
  for (const name of await readdir(diagrams)) {
    if (!name.endsWith(".svg")) continue;
    const path = resolve(diagrams, name);
    const svg = await readFile(path, "utf8");
    if (/\P{ASCII}|&#/u.test(svg)) continue;
    const latin = "unicode-range: U+0-FF,";
    if (!svg.includes(latin)) continue;
    await writeFile(path, svg.replace(/@font-face\s*\{[^}]+\}/g, (face) => face.includes(latin) ? face : ""));
  }
  const headers = await readFile(resolve(assets, "_headers"), "utf8");
  const themeHash = createHash("sha256").update(THEME_SCRIPT).digest("base64");
  // The policy's directives, from its header line (the file's comments may name them too).
  const policy = /^\s*Content-Security-Policy:\s*(.+)$/im.exec(headers)?.[1] ?? "";
  const directives = new Map(policy.split(";").map((directive) => directive.trim().split(/\s+/))
    .flatMap(([name, ...values]) => (name === undefined || name === "" ? [] : [[name.toLowerCase(), values] as const])));
  if (!directives.get("script-src")?.includes(`'sha256-${themeHash}'`)) throw new Error("Theme bootstrap CSP hash is stale");
  // The directive that governs style attributes: style-src-attr, falling back to style-src.
  const stylePolicy = directives.get("style-src-attr") ?? directives.get("style-src") ?? [];
  const { modified, render } = await import(pathToFileURL(resolve(web, ".prerender/entry-server.js")).href) as typeof import("../src/entry-server.js");
  // Every template is read before any page is written: a template's own file is also a page (the
  // docs' index is docs.html).
  const templates = new Map(await Promise.all(Object.values(ENTRIES).map(async (template) =>
    [template, await readFile(resolve(assets, template), "utf8")] as const)));
  for (const page of ALL_PAGES) {
    const { template, file } = route(page);
    const html = templates.get(template);
    if (html === undefined) throw new Error(`No built template ${template} for ${page}`);
    await mkdir(dirname(resolve(assets, file)), { recursive: true });
    const rendered = renderPage(html, render(page), ROOT_MARKER);
    checkStyleAttributes(file, rendered, stylePolicy);
    await writeFile(resolve(assets, file), rendered);
    if (page === "home" || page === "security") {
      const { path } = route(page);
      await writeFile(resolve(assets, `.${markdownPath(page) ?? ""}`), await pageMarkdown(rendered, path ?? "/"));
    }
  }
  // For coding agents: the guide, and beside each page its markdown (the home and security pages'
  // above, from their HTML), each from what the page is made of; and the OpenAPI document.
  await writeFile(resolve(assets, "get-started.md"), agentGuide(sdkPackage.version));
  await writeFile(resolve(assets, "compare.md"), compareMarkdown());
  await writeFile(resolve(assets, "reference.md"), await referenceMarkdown());
  await writeFile(resolve(assets, "openapi.json"), await openapi());
  for (const { slug, file } of DOCS) {
    await writeFile(resolve(assets, `.${docPath(slug)}.md`), docMarkdown(await docSource(file), file));
  }
  const urls = ALL_PAGES.flatMap((page) => {
    const { path } = route(page);
    const date = modified(page);
    return path === null ? [] : [`  <url><loc>${origin}${path}</loc>${date === null ? "" : `<lastmod>${date}</lastmod>`}</url>`];
  });
  const sitemap = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${urls.join("\n")}\n</urlset>\n`;
  await writeFile(resolve(assets, "sitemap.xml"), sitemap);
  await writeHeaders(headers);
}

try {
  await prerender();
} catch (error) {
  console.error("Prerender failed:", error);
  process.exitCode = 1;
}
