import { defineConfig } from "vite";
import path from "node:path";

export default defineConfig({
  build: {
    ssr: path.resolve(__dirname, "server/index.ts"),
    outDir: path.resolve(__dirname, "dist/server"),
    emptyOutDir: true,
    target: "node22",
    minify: "esbuild",
    rollupOptions: {
      output: {
        entryFileNames: "index.mjs",
        format: "es",
      },
    },
  },
});
