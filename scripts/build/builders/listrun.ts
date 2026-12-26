// ListRun frontend build configuration

import esbuild from "esbuild";
import CssModulesPlugin from "esbuild-css-modules-plugin";
import { promises as fsp } from "node:fs";
import path from "node:path";
import { createLoggerPlugin } from "../plugins/index.ts";
import type { BuildArgs } from "../types.ts";
import { DIST_DIR, NODE_MODULES_DIR } from "../config.ts";

const LISTRUN_ENTRY = "./crates/listrun/src/main.tsx";
const LISTRUN_OUT_DIR = path.join(DIST_DIR, "listrun");
const LISTRUN_HTML = `<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Listrun</title>
    <link rel="stylesheet" href="./main.css" />
  </head>
  <body>
    <div id="root"></div>
    <script type="module" src="./main.js"></script>
  </body>
</html>
`;

function createWriteHtmlPlugin(): esbuild.Plugin {
  return {
    name: "write-listrun-html",
    setup(build) {
      build.onEnd(async (result) => {
        if (result.errors.length > 0) {
          return;
        }
        await fsp.mkdir(LISTRUN_OUT_DIR, { recursive: true });
        await fsp.writeFile(path.join(LISTRUN_OUT_DIR, "index.html"), LISTRUN_HTML, "utf8");
      });
    },
  };
}

/**
 * Builds the built-in ListRun React/Preact frontend bundle into dist/listrun
 */
export async function buildListrun(args: BuildArgs): Promise<void> {
  const isWatchMode = args.serve;
  const config: esbuild.BuildOptions = {
    entryPoints: [LISTRUN_ENTRY],
    bundle: true,
    minify: args.isProd,
    sourcemap: !args.isProd,
    treeShaking: true,
    format: "esm",
    target: "esnext",
    platform: "browser",
    outdir: LISTRUN_OUT_DIR,
    outbase: "./crates/listrun/src",
    jsx: "automatic",
    jsxImportSource: "preact",
    plugins: [
      createLoggerPlugin("ListRun", 1, isWatchMode),
      CssModulesPlugin({
        localsConvention: "camelCase",
        pattern: "listrun-[local]-[hash]",
        targets: {},
      }),
      createWriteHtmlPlugin(),
    ],
    alias: {
      react: `${NODE_MODULES_DIR}/preact/compat/`,
      "react/jsx-runtime": `${NODE_MODULES_DIR}/preact/jsx-runtime`,
      "react-dom": `${NODE_MODULES_DIR}/preact/compat/`,
      "react-dom/*": `${NODE_MODULES_DIR}/preact/compat/*`,
    },
  };

  if (isWatchMode) {
    const ctx = await esbuild.context(config);
    await ctx.rebuild();
    ctx.watch();
  } else {
    await esbuild.build(config);
  }
}
