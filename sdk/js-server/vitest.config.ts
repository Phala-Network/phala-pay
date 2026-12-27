import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

const path = (relative: string) => fileURLToPath(new URL(relative, import.meta.url));

export default defineConfig({
  test: { environment: "node", include: ["test/**/*.test.ts"] },
  // What sdk/examples imports, which has no node_modules of its own.
  resolve: {
    alias: [
      { find: /^express$/, replacement: path("node_modules/express/index.js") },
      { find: /^@phala\/pay-server$/, replacement: path("src/index.ts") },
      { find: /^@phala\/pay-server\/helpers$/, replacement: path("src/helpers.ts") },
    ],
  },
});
