import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import type { Plugin } from "vite";
import { defineConfig } from "vitest/config";

// The server sends `default-src 'self'`, which blocks <style> elements added by script. Sonner and Radix's scroll lock
// add them, so drop the injection (their rules are in index.css) and fail the build if an upgrade moves the code.
function noInjectedStyles(): Plugin {
  const patches: [RegExp, string, string][] = [
    [/sonner[\\/]dist[\\/]index\.mjs$/, "if (!code || typeof document == 'undefined') return", "return"],
    [/react-style-singleton[\\/]dist[\\/]es2015[\\/]singleton\.js$/, "if (!document)", "if (true)"],
  ];
  const done = new Set<RegExp>();
  return {
    name: "no-injected-styles",
    apply: "build",
    transform(code, id) {
      const patch = patches.find(([file]) => file.test(id));
      if (!patch) return null;
      const [file, from, to] = patch;
      if (!code.includes(from)) this.error(`no-injected-styles: ${id} changed`);
      done.add(file);
      return { code: code.replace(from, to), map: null };
    },
    buildEnd(error) {
      if (!error && done.size !== patches.length) this.error("no-injected-styles: a patched module was not bundled");
    },
  };
}

export default defineConfig({
  plugins: [react(), tailwindcss(), noInjectedStyles()],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  // licences.txt: the text of every bundled package, read by packaging/notices.py
  build: { assetsInlineLimit: 0, modulePreload: { polyfill: false }, license: { fileName: "licences.txt" } },
  test: { environment: "jsdom", restoreMocks: true },
});
