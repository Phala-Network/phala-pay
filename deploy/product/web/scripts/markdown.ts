import { readFile } from "node:fs/promises";
import { DIAGRAMS_DIR, THEMES, describeDiagram, diagramName } from "./diagram-files.ts";
import { posix, resolve } from "node:path";
import type { Element, ElementContent, Root, RootContent, Text } from "hast";
import { toString } from "hast-util-to-string";
import rehypeAutolinkHeadings from "rehype-autolink-headings";
import rehypeSlug from "rehype-slug";
import rehypeStringify from "rehype-stringify";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import remarkRehype, { type Options as RemarkRehypeOptions } from "remark-rehype";
import sdkPackage from "../../../../sdk/js/package.json" with { type: "json" };
import { unified, type Pluggable, type PluggableList } from "unified";
import { visit } from "unist-util-visit";
import { DOCS, docPath } from "../src/content/docs.ts";
import { tokenize } from "./highlight.ts";
import { LONGEST_UNBROKEN, LONGEST_UNBROKEN_CODE, smartQuotes, splitIdentifier, splitUnits } from "../src/lib/typesetting.ts";

/**
 * The site's markdown, rendered at build time: GitHub-flavoured markdown (tables, task lists,
 * autolinks); headings with GitHub's anchors (rehype-slug uses github-slugger, so every
 * `file.md#section` link keeps working) and a link to themselves; code highlighted by the site's
 * highlighter (classes, no inline styles); and links rewritten for the site: to another rendered
 * doc, its page here; to the old API reference, /reference; to any other file in the repository,
 * that file on GitHub. Raw HTML in the markdown is dropped (remark-rehype's default), so a page
 * carries nothing the CSP would refuse, save one form the docs use as a link target: an empty
 * `<a id="…"></a>`, kept as an empty element with that id.
 */
export const REPO_ROOT = resolve(import.meta.dirname, "../../../..");
const REPO = "https://github.com/Phala-Network/phala-pay";
const SITE = "https://pay.phala.com";
const OLD_REFERENCE = /^https:\/\/phala-network\.github\.io\/phala-pay\/?(#.*)?$/;

export interface TocEntry { depth: 2 | 3; id: string; text: string }
export interface RenderedDoc { title: string; description: string; html: string; toc: TocEntry[] }

/**
 * The repository file `file` as the site publishes it: the quickstart's commands name the current
 * release for `X.Y.Z`, so they run as pasted.
 */
export async function docSource(file: string): Promise<string> {
  const source = await readFile(resolve(REPO_ROOT, file), "utf8");
  return file === "docs/quickstart.md" ? source.replaceAll("X.Y.Z", sdkPackage.version) : source;
}

const pathOfFile = new Map(DOCS.map(({ file, slug }) => [file, docPath(slug)]));

/** A link in the repository file `file`, as the site serves it. */
export function siteHref(href: string, file: string): string {
  const reference = OLD_REFERENCE.exec(href);
  if (reference !== null) return `/reference${reference[1] ?? ""}`;
  // A GitHub link to a doc this site renders (the OpenAPI document links that way) comes here too.
  const blob = `${REPO}/blob/main/`;
  if (href.startsWith(blob)) {
    const [path = "", hash] = href.slice(blob.length).split("#", 2);
    const page = pathOfFile.get(path);
    if (page !== undefined) return hash === undefined ? page : `${page}#${hash}`;
  }
  if (/^[a-z][a-z0-9+.-]*:/i.test(href) || href.startsWith("#") || href.startsWith("//")) return href;
  const [path = "", hash] = href.split("#", 2);
  const target = posix.normalize(posix.join(posix.dirname(file), path));
  const page = pathOfFile.get(target);
  if (page !== undefined) return hash === undefined ? page : `${page}#${hash}`;
  // A directory (no extension) opens as a tree on GitHub, a file as a blob.
  const kind = posix.extname(target) === "" ? "tree" : "blob";
  return `${REPO}/${kind}/main/${target}${hash === undefined ? "" : `#${hash}`}`;
}

/**
 * The repository file `file` as markdown to read on its own (`/docs/<slug>.md`, for coding agents):
 * its source, with every link absolute, to another doc's markdown where this site renders it.
 */
export function docMarkdown(source: string, file: string): string {
  const edits: { start: number; end: number; url: string }[] = [];
  visit(unified().use(remarkParse).use(remarkGfm).parse(source), ["link", "definition"], (node) => {
    if ((node.type !== "link" && node.type !== "definition") || /^(#|[a-z][a-z0-9+.-]*:)/i.test(node.url)) return;
    const start = node.position?.start.offset ?? 0;
    const at = source.slice(start, node.position?.end.offset).lastIndexOf(node.url);
    if (at === -1) throw new Error(`${file}: cannot find the link ${node.url}`);
    const [path = "", hash] = siteHref(node.url, file).split("#", 2);
    const absolute = path.startsWith("/") ? `${SITE}${path}${path.startsWith("/docs") ? ".md" : ""}` : path;
    edits.push({ start: start + at, end: start + at + node.url.length, url: hash === undefined ? absolute : `${absolute}#${hash}` });
  });
  return edits.sort((a, b) => b.start - a.start).reduce((result, { start, end, url }) => result.slice(0, start) + url + result.slice(end), source);
}

const text = (value: string): ElementContent => ({ type: "text", value });
const element = (tagName: string, properties: Element["properties"], children: ElementContent[]): Element =>
  ({ type: "element", tagName, properties, children });

/**
 * Each code block, highlighted and framed: a header with its language and a copy button (hidden
 * until src/docs-main.tsx wires it up), then the code, focusable so the keyboard scrolls it. A
 * Mermaid block becomes a pair of prebuilt images for the two themes.
 */
function rehypeCodeBlocks(file: string) {
  return async (tree: Root) => {
    const blocks: { parent: Element | Root; index: number; pre: Element; code: Element; lang: string }[] = [];
    visit(tree, "element", (node: Element, index, parent) => {
      if (node.tagName !== "pre" || index === undefined || parent === undefined) return;
      const code = node.children.find((child): child is Element => child.type === "element" && child.tagName === "code");
      if (code === undefined) return;
      const classes = Array.isArray(code.properties.className) ? code.properties.className.map(String) : [];
      const lang = classes.find((name) => name.startsWith("language-"))?.slice("language-".length) ?? "";
      blocks.push({ parent, index, pre: node, code, lang });
    });
    // A Mermaid diagram is its committed SVGs (`npm run diagrams`), numbered in the doc's order.
    let diagrams = blocks.filter(({ lang }) => lang === "mermaid").length;
    for (const { parent, index, pre, code, lang } of blocks.reverse()) {
      const source = toString(code).replace(/\n$/, "");
      if (lang === "mermaid") {
        parent.children.splice(index, 1, await diagram(file, diagrams, source));
        diagrams -= 1;
        continue;
      }
      const lines = await tokenize(source, lang === "typescript" ? "ts" : lang);
      code.children = lines.flatMap((line, index) => [...(index > 0 ? [text("\n")] : []), ...line.map((token) =>
        token.className === undefined ? text(token.text) : element("span", { className: [token.className] }, [text(token.text)]))]);
      pre.properties = { tabIndex: 0 };
      const header = element("div", { className: ["code-block-header"] }, [
        element("span", {}, [text(lang === "" ? "text" : lang)]),
        element("button", { type: "button", className: ["code-block-copy"], dataCopy: "", ariaLive: "polite", hidden: true }, [text("Copy")]),
      ]);
      parent.children.splice(index, 1, element("div", { className: ["code-block"], dataLanguage: lang }, [header, pre]));
    }
  };
}

/**
 * A doc's `index`th diagram (from 1): its light and its dark SVG, the page's theme showing one
 * (src/index.css), each sized from its viewBox and described by the diagram's own content. The
 * build only reads them; one missing means the committed diagrams are stale.
 */
async function diagram(file: string, index: number, source: string): Promise<Element> {
  const alt = describeDiagram(source);
  const images = await Promise.all(THEMES.map(async (theme) => {
    const name = diagramName(file, index, theme);
    let svg: string;
    try {
      svg = await readFile(resolve(DIAGRAMS_DIR, name), "utf8");
    } catch {
      throw new Error(`public/diagrams/${name} is missing for ${file}'s diagram ${index}: run \`npm run diagrams\` in deploy/product/web and commit the result`);
    }
    const [, width = "0", height = "0"] = /viewBox="[\d.-]+ [\d.-]+ ([\d.]+) ([\d.]+)"/.exec(svg) ?? [];
    return element("img", {
      src: `/diagrams/${name}`, alt, width: Math.round(Number(width)), height: Math.round(Number(height)),
      loading: "lazy", decoding: "async", className: [`diagram-${theme}`],
    }, []);
  }));
  // Keep the SVG in image mode even at full size. A standalone SVG document would
  // inherit the page CSP, which blocks Mermaid's embedded font and style rules.
  const id = `diagram-${index}`;
  const caption = element("figcaption", {}, [
    element("button", { type: "button", popovertarget: id }, [text("Open the diagram full size")]),
  ]);
  const viewer = element("div", { id, popover: "auto", className: ["diagram-viewer"] }, [
    element("button", { type: "button", popovertarget: id, popovertargetaction: "hide" }, [text("Close diagram")]),
    ...images,
  ]);
  return element("figure", { className: ["diagram"] }, [...images, caption, viewer]);
}

/**
 * Links rewritten for the site; and a task list's checkbox (read-only, as GitHub renders it) named by
 * its item's text, which it otherwise only sits beside.
 */
function rehypeLinks(file: string) {
  return (tree: Root) => {
    visit(tree, "element", (node: Element) => {
      if (node.tagName === "a" && typeof node.properties.href === "string") node.properties.href = siteHref(node.properties.href, file);
      if (node.tagName === "li" && Array.isArray(node.properties.className) && node.properties.className.includes("task-list-item")) {
        const box = node.children.find((child): child is Element => child.type === "element" && child.tagName === "input");
        const label = node.children.filter((child) => !(child.type === "element" && /^(ul|ol)$/.test(child.tagName)));
        if (box !== undefined) box.properties.ariaLabel = toString({ type: "root", children: label }).trim();
      }
    });
  };
}

/** Typographic quotes and apostrophes in the text, as the site's own copy has them; code as written. */
function rehypeQuotes() {
  return (tree: Root) => {
    let before = "";
    const walk = (nodes: (RootContent | ElementContent)[]) => {
      for (const node of nodes) {
        if (node.type === "text") {
          const source = node.value;
          node.value = smartQuotes(source, before);
          before = source.at(-1) ?? before;
        } else if (node.type === "element") {
          const inline = /^(a|em|strong|del|code|span)$/.test(node.tagName);
          if (!inline) before = "";
          if (node.tagName === "code" || node.tagName === "pre") before = toString(node).at(-1) ?? before;
          else walk(node.children);
          if (!inline) before = "";
        }
      }
    };
    walk(tree.children);
  };
}

/**
 * Line breaks where they read well. The units of src/lib/typesetting.ts ("ERC-20", "Phala Pay",
 * "~7 s") are kept whole (`unbroken`, src/index.css); so is inline code of up to
 * LONGEST_UNBROKEN_CODE characters outside a table and a heading from a 360px screen (`code-whole`;
 * rehypeTables segments a table's), and each identifier of up to LONGEST_UNBROKEN characters in
 * any code. A
 * longer one, an identifier or a URL in text,
 * and any in a heading (set larger) break only where they divide (`splitIdentifier`): after `_`,
 * `/`, `.`, `-`, … or before a capital; a part longer still (a hash) anywhere.
 */
function rehypeLineBreaks() {
  const kept = (value: string) => element("span", { className: ["unbroken"] }, [text(value)]);
  const divide = (word: string, keepParts: boolean): ElementContent[] => splitIdentifier(word).flatMap((part, index): ElementContent[] => [
    ...(index === 0 ? [] : [element("wbr", {}, [])]),
    keepParts && part.length <= LONGEST_UNBROKEN ? kept(part) : text(part),
  ]);
  const words = (value: string, each: (word: string) => ElementContent[]) =>
    value.split(/(\s+)/).flatMap((word) => word === "" ? [] : /^\s+$/.test(word) ? [text(word)] : each(word));
  const parts = (value: string, heading: boolean): ElementContent[] => splitUnits(value).flatMap((part, index) =>
    index % 2 === 1 && !heading ? [kept(part)]
      : words(part, (word) => word.length <= LONGEST_UNBROKEN && !heading ? [kept(word)] : divide(word, true)));
  // Short code is kept whole where the column holds it (`code-whole`, src/index.css); narrower, it
  // breaks where it divides, as longer code does.
  const code = (value: string, heading: boolean): ElementContent[] => !heading && value.length <= LONGEST_UNBROKEN_CODE
    ? [element("span", { className: ["code-whole"] }, parts(value, heading))]
    : parts(value, heading);
  // A list's separator ("Set up · Test") ends its line, never starts one.
  const prose = (value: string): ElementContent[] => splitUnits(value.replace(/ (?=·\s)/g, "\u00a0")).flatMap((part, index) =>
    index % 2 === 1 ? [kept(part)]
      : words(part, (word) => word.length <= LONGEST_UNBROKEN ? [text(word)] : divide(word, false)));
  // In a table, code is left as rehypeTables segmented it.
  const walk = (children: ElementContent[], inTable: boolean, heading = false): ElementContent[] => children.flatMap((child) => {
    if (child.type === "text") return prose(child.value);
    if (child.type !== "element" || child.tagName === "pre" || child.tagName === "svg") return [child];
    if (child.tagName === "code") {
      if (!inTable) child.children = child.children.flatMap((part) => part.type === "text" ? code(part.value, heading) : [part]);
    } else {
      child.children = walk(child.children, inTable || child.tagName === "table", heading || /^h[1-6]$/.test(child.tagName));
    }
    return [child];
  });
  // A short last word stays with the word before it, where the browser's own setting (`text-wrap:
  // pretty`) finds no better break around code kept whole, or has none.
  const keepLastWord = (block: Element) => {
    const texts: Text[] = [];
    visit(block, "text", (node) => { texts.push(node); });
    let last = "";
    for (const node of texts.reverse()) {
      const [, before = "", after = ""] = /^([^]*)\s(\S*)$/.exec(node.value) ?? [];
      if (before === "" && after === "" && !/^\s$/.test(node.value)) { last = `${node.value}${last}`; continue; }
      last = `${after}${last}`;
      if (last !== "" && last.length <= 8) node.value = `${before}\u00a0${after}`;
      return;
    }
  };
  return (tree: Root) => {
    tree.children = tree.children.flatMap((child): RootContent[] => child.type === "doctype" ? [child] : walk([child], false));
    visit(tree, "element", (node: Element) => {
      const nested = node.children.some((child) => child.type === "element" && /^(p|ul|ol|div|table|pre|figure|blockquote)$/.test(child.tagName));
      if (/^(p|li|td)$/.test(node.tagName) && !nested && toString(node).split(/\s+/).length >= 5) keepLastWord(node);
    });
  };
}

/** The page's title (its H1, removed from the body: the page sets it), outline, and first paragraph. */
/**
 * Each table, ready to stack on a phone (src/index.css): every cell carries its column's header
 * as `data-label`, shown above it once rows become blocks, and the table keeps its roles
 * explicitly, as a table restyled with `display: block` can lose them.
 */
function rehypeTables() {
  return (tree: Root) => {
    visit(tree, "element", (table: Element) => {
      if (table.tagName !== "table") return;
      table.properties.role = "table";
      const headers: string[] = [];
      visit(table, "element", (node: Element) => {
        if (node.tagName === "thead" || node.tagName === "tbody") node.properties.role = "rowgroup";
        if (node.tagName === "tr") node.properties.role = "row";
        if (node.tagName === "th") {
          node.properties.role = "columnheader";
          headers.push(toString(node).trim());
          // A column's name of a few words stays on one line (src/index.css, `unbroken`).
          if (toString(node).trim().length <= 24) node.properties.className = ["unbroken"];
        }
      });
      // An identifier in a cell wraps where it divides (`TOPUP_ADMIN_` / `PUBLIC_KEY`) and nowhere
      // else (kept whole, it would widen its column and fold the others' headers): each word's parts between separators are kept whole (`unbroken`, src/index.css),
      // with a word-break opportunity after each separator; spaces still break.
      visit(table, "element", (code: Element) => {
        if (code.tagName !== "code") return;
        code.children = code.children.flatMap((child) => child.type !== "text" ? [child]
          : child.value.split(/(\s+)/).flatMap((word): ElementContent[] => /^\s*$/.test(word) ? [text(word)]
            : word.split(/(?<=[_./:(,=|])/).flatMap((part, index): ElementContent[] => {
              const kept = element("span", { className: ["unbroken"] }, [text(part)]);
              return index === 0 ? [kept] : [element("wbr", {}, []), kept];
            })));
      });
      // An index (a first column of short links or package names, as the docs' own index) keeps
      // each of those on one line.
      const firsts: Element[] = [];
      visit(table, "element", (row: Element) => {
        const first = row.tagName === "tr" ? row.children.find((child): child is Element => child.type === "element" && child.tagName === "td") : undefined;
        if (first !== undefined) firsts.push(first);
      });
      const short = (cell: Element) => toString(cell).trim().length <= 24 &&
        cell.children.every((child) => (child.type === "text" && child.value.trim() === "") || (child.type === "element" && (child.tagName === "a" || child.tagName === "code")));
      if (firsts.length > 0 && (headers[0] === "Document" || firsts.every(short))) {
        table.properties.className = ["index"];
      }
      visit(table, "element", (row: Element) => {
        if (row.tagName !== "tr") return;
        row.children
          .filter((child): child is Element => child.type === "element" && child.tagName === "td")
          .forEach((cell, index) => {
            cell.properties.role = "cell";
            const label = headers[index];
            if (label !== undefined && label !== "") cell.properties.dataLabel = label;
          });
      });
    });
  };
}

function rehypeOutline(outline: { title: string; description: string; toc: TocEntry[] }) {
  return (tree: Root) => {
    tree.children = tree.children.filter((node) => {
      if (node.type !== "element" || node.tagName !== "h1" || outline.title !== "") return true;
      outline.title = toString(node).trim();
      return false;
    });
    visit(tree, "element", (node: Element) => {
      if ((node.tagName === "h2" || node.tagName === "h3") && typeof node.properties.id === "string") {
        outline.toc.push({ depth: node.tagName === "h2" ? 2 : 3, id: node.properties.id, text: toString(node).trim() });
      }
      // Hidden where the page shows its own outline (src/index.css).
      if (node.tagName === "p" && toString(node).startsWith("Contents:")) node.properties.className = ["doc-contents"];
      if (node.tagName === "p" && outline.description === "") outline.description = toString(node).replace(/\s+/g, " ").trim();
    });
  };
}

/** The changelog's versions shown open; the earlier ones fold under one native disclosure. */
const CHANGELOG_OPEN_VERSIONS = 10;
const EARLIER_VERSIONS_ID = "earlier-versions";

/**
 * The changelog as Linear's reads: each version's date a small mono label above its number, the
 * latest CHANGELOG_OPEN_VERSIONS versions open, and the earlier ones folded in one `<details>` (no
 * script; a link to an earlier version opens it, src/docs-main.tsx), which the outline lists as
 * one entry in their place.
 */
function rehypeChangelog(outline: { toc: TocEntry[] }) {
  return (tree: Root) => {
    const versions: number[] = [];
    tree.children.forEach((node, index) => {
      if (node.type !== "element" || node.tagName !== "h2") return;
      const last = node.children.at(-1);
      const dated = last?.type === "text" ? /^\s*-\s*(\d{4}-\d{2}-\d{2})\s*$/.exec(last.value) : null;
      if (dated === null || dated[1] === undefined) return;
      versions.push(index);
      // The outline names the version alone; its date is the label above it.
      const entry = outline.toc.find(({ id }) => id === node.properties.id);
      if (entry !== undefined) entry.text = entry.text.replace(/\s*-\s*\d{4}-\d{2}-\d{2}\s*$/, "");
      node.children = [
        element("span", { className: ["changelog-date"] }, [element("time", { dateTime: dated[1] }, [text(dated[1])])]),
        ...node.children.slice(0, -1),
      ];
    });
    const fold = versions[CHANGELOG_OPEN_VERSIONS];
    if (fold === undefined) return;
    const earlier = tree.children.splice(fold).filter((node): node is ElementContent => node.type !== "doctype");
    const folded = new Set<string>();
    visit({ type: "root", children: earlier }, "element", (node: Element) => {
      if (typeof node.properties.id === "string") folded.add(node.properties.id);
    });
    const count = versions.length - CHANGELOG_OPEN_VERSIONS;
    tree.children.push(element("details", { id: EARLIER_VERSIONS_ID, className: ["changelog-earlier"] }, [
      element("summary", {}, [text(`Earlier versions (${count})`)]),
      ...earlier,
    ]));
    const at = outline.toc.findIndex(({ id }) => folded.has(id));
    outline.toc = outline.toc.filter(({ id }) => !folded.has(id));
    outline.toc.splice(at === -1 ? outline.toc.length : at, 0, { depth: 2, id: EARLIER_VERSIONS_ID, text: "Earlier versions" });
  };
}

/** At most 160 characters, cut at a word, for a meta description. */
export function summarize(value: string): string {
  if (value.length <= 160) return value;
  const cut = value.slice(0, 157);
  return `${cut.slice(0, cut.lastIndexOf(" "))}…`;
}

const anchors = {
  behavior: "append",
  test: ["h2", "h3", "h4"],
  properties: { className: ["heading-anchor"], ariaHidden: "true", tabIndex: -1 },
  content: text("#"),
} as const;

type HtmlHandler = NonNullable<NonNullable<RemarkRehypeOptions["handlers"]>["html"]>;

/**
 * Named anchors (`<a id="account-credentials"></a>`) as empty elements with their ids; any other
 * raw HTML, nothing. Inline in a paragraph, its opening tag is a node of its own (its `</a>`, the
 * next, is dropped).
 */
const namedAnchor: HtmlHandler = (_state, node: { value: string }) => {
  if (!/^(?:<a id="[\w-]+">(?:<\/a>)?\s*)+$/.test(node.value)) return undefined;
  return [...node.value.matchAll(/id="([\w-]+)"/g)].map(([, id]) => element("span", { id }, []));
};

async function toHtml(source: string, plugins: PluggableList): Promise<string> {
  return String(await unified().use(remarkParse).use(remarkGfm).use(remarkRehype, { handlers: { html: namedAnchor } }).use(plugins).use(rehypeStringify).process(source));
}

/** Renders a markdown file of the repository, given by its path from the repository root. */
export async function renderDoc(file: string): Promise<RenderedDoc> {
  const source = await docSource(file);
  const outline = { title: "", description: "", toc: [] as TocEntry[] };
  const html = await toHtml(source, [
    rehypeSlug, rehypeQuotes, [rehypeOutline, outline], ...(file === "CHANGELOG.md" ? [[rehypeChangelog, outline] satisfies Pluggable] : []),
    [rehypeAutolinkHeadings, anchors], [rehypeLinks, file], [rehypeCodeBlocks, file], rehypeTables, rehypeLineBreaks,
  ]);
  return { title: outline.title, description: summarize(outline.description), html, toc: outline.toc };
}

/** A short description (an API field's, an operation's), its links rewritten as `file`'s are. */
export async function renderFragment(source: string, file: string): Promise<string> {
  return toHtml(source, [rehypeQuotes, [rehypeLinks, file], [rehypeCodeBlocks, file], rehypeTables, rehypeLineBreaks]);
}

/** `Request ids` → `Request-ids`, as Redoc wrote its section anchors. */
export const sectionSlug = (title: string) => title.trim().replace(/\s+/g, "-");

/**
 * A section of a longer text (the API reference's introduction), its headings' ids under `prefix`
 * as Redoc wrote them (`section/Errors/deposit_not_final`), so links to the old reference resolve.
 */
export async function renderSection(source: string, file: string, prefix: string): Promise<{ html: string; children: { id: string; title: string }[] }> {
  const children: { id: string; title: string }[] = [];
  // The section is one level under the page's H2, so its headings go one level down too.
  const ids = () => (tree: Root) => {
    visit(tree, "element", (node: Element) => {
      if (!/^h[1-4]$/.test(node.tagName)) return;
      node.tagName = `h${Number(node.tagName.slice(1)) + 1}`;
      const title = toString(node).trim();
      node.properties.id = `${prefix}/${sectionSlug(title)}`;
      children.push({ id: node.properties.id, title });
    });
  };
  const html = await toHtml(source, [ids, rehypeQuotes, [rehypeAutolinkHeadings, { ...anchors, test: ["h3", "h4", "h5"] }], [rehypeLinks, file], [rehypeCodeBlocks, file], rehypeTables, rehypeLineBreaks]);
  return { html, children };
}
