import { defineConfig } from "vitest/config";
import { fileURLToPath } from "node:url";

// The repository root (`middleware/`), so the editor can glob the payload
// templates in ../payloads/templates from the dev server.
const repoRoot = fileURLToPath(new URL("..", import.meta.url));

export default defineConfig({
  base: "./",
  server: {
    // Web Serial needs a secure context; localhost qualifies.
    host: "localhost",
    fs: { allow: [repoRoot] },
  },
  build: {
    // Top-level await (binaryen inside the AssemblyScript compiler).
    target: "esnext",
    chunkSizeWarningLimit: 16000,
  },
  optimizeDeps: {
    exclude: ["assemblyscript"],
  },
  test: {
    environment: "node",
    include: ["test/**/*.test.ts"],
    testTimeout: 20000,
    // mwctl.wasm waits for its serial port through JavaScript Promise
    // Integration (src/mwctl/host.ts), which Node 24 has behind this flag
    // and Chrome has by default.
    execArgv: ["--experimental-wasm-jspi"],
    // `npm run test:coverage` (CI): line coverage of src/ for SonarCloud. The
    // lcov paths are relative to the repository root, where the scan runs.
    coverage: {
      provider: "v8",
      include: ["src/**/*.ts"],
      reporter: ["text-summary", ["lcov", { projectRoot: repoRoot }]],
      reportsDirectory: "coverage",
    },
  },
});
