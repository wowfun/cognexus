import { copyFile, mkdir, rm } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";

const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const distDir = resolve(rootDir, "dist");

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

await copyFile(resolve(rootDir, "index.html"), resolve(distDir, "index.html"));
console.log("Built cnx-float frontend into dist/");
