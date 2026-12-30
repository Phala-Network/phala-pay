import type { Element, ElementContent, Root } from "hast";
import { toString } from "hast-util-to-string";
import rehypeParse from "rehype-parse";
import rehypeRemark from "rehype-remark";
import remarkGfm from "remark-gfm";
import remarkStringify from "remark-stringify";
import { unified } from "unified";
import { SKIP, visit } from "unist-util-visit";
import { ALL_PAGES, isStaticPage, markdownPath, route } from "../src/content/template.ts";

const SITE = "https://pay.phala.com";

/** A link on the page `path`, absolute, and to another page's markdown where it has one. */
function markdownHref(href: string, path: string): string {
  const url = new URL(href, `${SITE}${path}`);
  if (url.origin !== SITE) return href;
  const page = ALL_PAGES.find((candidate) => route(candidate).path === url.pathname);
  // A part of a page has its anchor in the page's HTML; a doc's headings give its markdown the same.
  if (page === undefined || (isStaticPage(page) && url.hash !== "")) return url.href;
  return `${SITE}${markdownPath(page) ?? url.pathname}${url.hash}`;
}

/** Not content, or content the page has twice: marked `data-markdown="omit"` in the page's own source. */
function omitted({ tagName, properties }: Element): boolean {
  return /^(?:button|noscript|script|style|svg|template)$/.test(tagName) || properties.hidden === true
    || properties.ariaHidden === "true" || properties.dataMarkdown === "omit";
}

/**
 * The prerendered page's `<main>`, made plain: a picture becomes its text alternative, a question
 * its heading, and what only the layout sets apart gets a space, or a colon before a line of its own.
 */
function rehypePlain(path: string) {
  return (tree: Root) => {
    let main: Element | undefined;
    visit(tree, "element", (node) => {
      if (node.tagName === "main") main = node;
    });
    if (main === undefined) throw new Error(`${path} has no <main>`);
    tree.children = [main];
    // React's text separators.
    visit(tree, "comment", (_node, index, parent) => {
      if (parent === undefined || index === undefined) return;
      parent.children.splice(index, 1);
      return [SKIP, index];
    });
    visit(tree, "element", (node, index, parent) => {
      if (parent === undefined || index === undefined) return;
      if (omitted(node)) {
        parent.children.splice(index, 1);
        return [SKIP, index];
      }
      if (node.properties.role === "img") {
        node.tagName = "p";
        node.children = [{ type: "text", value: String(node.properties.ariaLabel) }];
      }
    });
    visit(tree, "element", (node) => {
      if (node.tagName === "pre") return SKIP;
      // A box left empty (a button's) stands between nothing.
      node.children = node.children.filter((child) => child.type !== "element" || child.tagName !== "div" || toString(child).trim() !== "");
      if (node.tagName === "summary") {
        node.tagName = "h3";
        node.children = [{ type: "text", value: toString(node) }];
      }
      if (node.tagName === "a" && typeof node.properties.href === "string") node.properties.href = markdownHref(node.properties.href, path);
      node.children = node.children.flatMap((child, at): ElementContent[] => {
        const before = node.children[at - 1];
        if (child.type !== "element" || before?.type !== "element" || child.tagName !== before.tagName || !/^(?:a|span)$/.test(child.tagName)) return [child];
        const classes = child.properties.className;
        return [{ type: "text", value: Array.isArray(classes) && classes.includes("block") ? ": " : " " }, child];
      });
      return undefined;
    });
  };
}

/** A prerendered page as markdown, for coding agents: the same content, converted, never a second copy. */
export async function pageMarkdown(html: string, path: string): Promise<string> {
  return String(await unified().use(rehypeParse).use(rehypePlain, path).use(rehypeRemark).use(remarkGfm)
    .use(remarkStringify, { bullet: "-", rule: "-" }).process(html));
}
