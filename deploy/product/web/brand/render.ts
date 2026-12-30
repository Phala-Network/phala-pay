// Renders the site's static images into public/ from the SVGs committed beside this script, in the
// pinned Playwright's Chromium, with the page's own bundled typefaces: `pnpm run brand`,
// then commit the PNGs. The page links them from index.html; public/_headers sets their caching.
import { chromium } from "@playwright/test";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const web = resolve(import.meta.dirname, "..");
/** The page's own typefaces, inlined. */
const FONTS = [
  ["Geist Variable", "100 900", "@fontsource-variable/geist/files/geist-latin-wght-normal.woff2"],
  ["Marcellus", "400", "@fontsource/marcellus/files/marcellus-latin-400-normal.woff2"],
].map(([family, weight, file]) => `@font-face { font-family: "${family}"; font-weight: ${weight}; src: url(data:font/woff2;base64,${
  readFileSync(createRequire(import.meta.url).resolve(file ?? "")).toString("base64")}) format("woff2"); }`).join("\n");

const IMAGES: { source: string; output: string; size: [number, number] }[] = [
  { source: "brand/og-image.svg", output: "public/og-image.png", size: [1200, 630] },
  { source: "public/favicon.svg", output: "public/favicon-32.png", size: [32, 32] },
  // The manifest's icons: the mark as it is, and full-bleed for Android's maskable icons.
  { source: "brand/mark-light.svg", output: "public/icon-192.png", size: [192, 192] },
  { source: "brand/mark-light.svg", output: "public/icon-512.png", size: [512, 512] },
  { source: "brand/app-icon.svg", output: "public/icon-maskable-512.png", size: [512, 512] },
  { source: "brand/app-icon.svg", output: "public/apple-touch-icon.png", size: [180, 180] },
];

const browser = await chromium.launch();
try {
  for (const { source, output, size } of IMAGES) {
    const [width, height] = size;
    const page = await browser.newPage({ viewport: { width, height }, deviceScaleFactor: 1 });
    const svg = readFileSync(resolve(web, source), "utf8");
    await page.setContent(
      `<!doctype html><style>
        ${FONTS}
        html, body { margin: 0; background: transparent; }
        svg { display: block; width: ${width}px; height: ${height}px; }
      </style>${svg}`,
    );
    await page.evaluate(async () => {
      await Promise.all([...document.fonts].map((face) => face.load()));
    });
    writeFileSync(resolve(web, output), await page.screenshot({ omitBackground: true }));
    await page.close();
    console.log(`${output} (${width}×${height})`);
  }
} finally {
  await browser.close();
}
