import { existsSync, realpathSync } from "node:fs";
import { copyFile, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";

const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const distDir = resolve(rootDir, "dist");
const requireFromRoot = createRequire(join(rootDir, "package.json"));

await rm(distDir, { recursive: true, force: true });
await mkdir(distDir, { recursive: true });

const enableSourcemap = process.env.CNX_SOURCEMAP === "1";

await esbuild.build({
  entryPoints: [resolve(rootDir, "src/main.ts")],
  outfile: resolve(distDir, "app.js"),
  bundle: true,
  format: "iife",
  target: ["es2022"],
  sourcemap: enableSourcemap,
  minify: true,
});

await esbuild.build({
  entryPoints: [resolve(rootDir, "src/styles/float.css")],
  outfile: resolve(distDir, "app.css"),
  bundle: true,
  minify: true,
});

const coreRoot = dirname(realpathSync(requireFromRoot.resolve("@pretty-aui/core/package.json")));
const noticeCandidates = [
  join(coreRoot, "LICENSE"),
  join(coreRoot, "THIRD_PARTY_NOTICES.md"),
  resolve(rootDir, "src/ui/THIRD_PARTY_NOTICES.md"),
].filter((filePath, idx, arr) => existsSync(filePath) && arr.indexOf(filePath) === idx);
if (noticeCandidates.length === 0) {
  throw new Error("Could not locate @pretty-aui/core LICENSE / THIRD_PARTY_NOTICES.md");
}
const noticeContents = await Promise.all(noticeCandidates.map((p) => readFile(p, "utf8")));
await writeFile(resolve(distDir, "THIRD_PARTY_NOTICES.txt"), noticeContents.join("\n"));

await copyFile(resolve(rootDir, "index.html"), resolve(distDir, "index.html"));
console.log("Built cnx-float frontend into dist/");
