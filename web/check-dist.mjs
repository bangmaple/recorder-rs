// Fails when the committed dist/ is not what the sources build. Run after `npm ci`.
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const web = fileURLToPath(new URL(".", import.meta.url));
const scratch = existsSync("/home/claude-tmp") ? "/home/claude-tmp" : tmpdir();
const built = mkdtempSync(join(scratch, "web-dist-"));
const files = (dir) =>
  readdirSync(dir, { recursive: true })
    .filter((name) => statSync(join(dir, name)).isFile())
    .sort();

let different;
try {
  execFileSync(process.execPath, [join(web, "node_modules/vite/bin/vite.js"), "build", "--outDir", built, "--emptyOutDir", "--logLevel", "warn"], {
    cwd: web,
    stdio: "inherit",
  });
  const dist = join(web, "dist");
  const names = new Set([...files(dist), ...files(built)]);
  different = [...names].filter(
    (name) => !existsSync(join(dist, name)) || !existsSync(join(built, name)) || !readFileSync(join(dist, name)).equals(readFileSync(join(built, name))),
  );
} finally {
  rmSync(built, { recursive: true, force: true });
}
if (different.length) {
  console.error(`web/dist is stale (run "npm run build"): ${different.join(", ")}`);
  process.exit(1);
}
console.log("web/dist matches the sources");
