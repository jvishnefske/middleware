// Library build of the browser deploy API (`src/deploy/index.ts`), so a
// page that is not this app can sign and upload a payload over Web Serial
// without forking the protocol.
//
// It exists for `aluda-app`, an egui/wasm app in a sibling repository
// whose build pipeline (trunk) has no bundler: a wasm-bindgen
// `module = "..."` import is resolved by the browser at page load, so what
// that page imports has to be one self-contained ES module with no bare
// specifiers. This emits exactly that.
//
// `npm run build:deploy` writes `dist-deploy/`:
//
//   mw-deploy.js          the module, every dependency inlined
//   assets/*.wasm         the protocol-wasm module it loads at runtime
//
// Copy the **directory**, not just the .js: the Rust protocol module is
// fetched relative to the JS, and it is where every byte layout comes
// from. `npm run build:wasm` must have run first.

import { defineConfig } from "vite";
import { resolve } from "node:path";

export default defineConfig({
  // Relative asset URLs, so the bundle can sit anywhere under a page.
  base: "./",
  // No `public/` copy: this is a library, not the app, and the app's
  // firmware manifest has no business in it.
  publicDir: false,
  build: {
    outDir: "dist-deploy",
    emptyOutDir: true,
    // Top-level await, as the app build needs for the same reason.
    target: "esnext",
    lib: {
      entry: resolve(import.meta.dirname, "src/deploy/index.ts"),
      formats: ["es"],
      fileName: () => "mw-deploy.js",
    },
    rollupOptions: {
      // Nothing is external: a consumer imports one file.
      external: [],
    },
  },
});
