import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import fs from "node:fs";
import path from "node:path";

/**
 * Rewrites barrel `import { Icon } from "lucide-react"` to direct icon file imports
 * so Rollup/Vite transforms ~10 modules instead of the entire 1,600+ icon barrel.
 */
function lucideDirectImports(): Plugin {
  const iconsDir = path.resolve(__dirname, "node_modules/lucide-react/dist/esm/icons");
  const toKebab = (name: string) =>
    name
      .replace(/([a-z0-9])([A-Z])/g, "$1-$2")
      .replace(/([a-zA-Z])([0-9])/g, "$1-$2")
      .toLowerCase();

  return {
    name: "sideband-lucide-direct-imports",
    enforce: "pre",
    transform(code, id) {
      if (!id.endsWith(".tsx") && !id.endsWith(".ts")) return null;
      if (!code.includes("lucide-react")) return null;
      const rewritten = code.replace(
        /import\s*\{([^}]+)\}\s*from\s*["']lucide-react["'];?/g,
        (full, specifiers: string) => {
          const lines: string[] = [];
          for (const part of specifiers.split(",")) {
            const trimmed = part.trim();
            if (!trimmed) continue;
            const [orig, alias] = trimmed.split(/\s+as\s+/);
            const local = (alias ?? orig).trim();
            const kebab = toKebab(orig.trim());
            const iconFile = path.join(iconsDir, `${kebab}.js`);
            if (!fs.existsSync(iconFile)) return full;
            lines.push(`import ${local} from "lucide-react/dist/esm/icons/${kebab}.js";`);
          }
          return lines.join("\n");
        }
      );
      return rewritten === code ? null : { code: rewritten, map: null };
    },
  };
}

export default defineConfig({
  root: path.resolve(__dirname, "web"),
  plugins: [lucideDirectImports(), react()],
  server: {
    host: "127.0.0.1",
    port: 47820,
    strictPort: true,
    proxy: {
      "/api": {
        target: "http://127.0.0.1:47821",
        changeOrigin: true,
      },
      "/audio": {
        target: "http://127.0.0.1:47821",
        changeOrigin: true,
      },
      "/oauth": {
        target: "http://127.0.0.1:47821",
        changeOrigin: true,
      },
    },
  },
  build: {
    outDir: path.resolve(__dirname, "dist/web"),
    emptyOutDir: true,
    target: "safari16",
  },
});
