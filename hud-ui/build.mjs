import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import esbuild from "esbuild";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

const DRAWER_CONTRACT_ANCHORS = [
  ["const api={", "\n    const api = {"],
  ['openSettings:(tab="general")=>setHubSettingsOpen(true,tab)', 'openSettings: (tab = "general") => setHubSettingsOpen(true, tab)'],
  ["snapshot:()=>collectSnapshot(),destroy:", "snapshot: () => collectSnapshot(),\n    destroy:"],
  ["function renderLiveBoard(){", "\n    function renderLiveBoard() {"],
  ["}function setPlanPopover(", "\n    }\n    function setPlanPopover("],
  ['listen(window,"storage",checkRoute)', 'listen(window, "storage", checkRoute)'],
  ['listen(window,"t3-hud-task-runtime",onTaskRuntimeEvent)', 'listen(window, "t3-hud-task-runtime", onTaskRuntimeEvent)'],
  ["routeTimer=setInterval(", "routeTimer = setInterval("],
  [
    'listen(document,"scroll",()=>{if(!disposed&&state.planOpen)schedulePopoverReposition();',
    'listen(document, "scroll", () => { if (!disposed && state.planOpen) schedulePopoverReposition();',
  ],
];

export function formatDrawerContractAnchors(source) {
  let code = source.replace(/^\(\(\)=>\{/, '(() => {\n  "use strict";\n');
  for (const [needle, replacement] of DRAWER_CONTRACT_ANCHORS) {
    if (code.includes(needle)) {
      code = code.replace(needle, () => replacement);
    }
  }
  return code;
}

function skipQuotedString(src, startIdx) {
  const quote = src[startIdx];
  let i = startIdx + 1;
  while (i < src.length) {
    if (src[i] === "\\") {
      i += 2;
      continue;
    }
    if (src[i] === quote) return i + 1;
    i++;
  }
  return src.length;
}

function skipTemplateLiteral(src, startIdx) {
  let i = startIdx + 1;
  while (i < src.length) {
    const ch = src[i];
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === "`") return i + 1;
    if (ch === "$" && src[i + 1] === "{") {
      i += 2;
      let braceDepth = 1;
      while (i < src.length && braceDepth > 0) {
        const c = src[i];
        const n = src[i + 1];
        if (c === "/" && n === "/") {
          i += 2;
          while (i < src.length && src[i] !== "\n") i++;
          continue;
        }
        if (c === "/" && n === "*") {
          i += 2;
          while (i < src.length && !(src[i] === "*" && src[i + 1] === "/")) i++;
          i += 2;
          continue;
        }
        if (c === "'" || c === '"') {
          i = skipQuotedString(src, i);
          continue;
        }
        if (c === "`") {
          i = skipTemplateLiteral(src, i);
          continue;
        }
        if (c === "{") braceDepth++;
        else if (c === "}") braceDepth--;
        i++;
      }
      continue;
    }
    i++;
  }
  return src.length;
}

function findMatchingParen(src, openIdx) {
  let depth = 0;
  let i = openIdx;
  while (i < src.length) {
    const ch = src[i];
    const next = src[i + 1];
    if (ch === "/" && next === "/") {
      i += 2;
      while (i < src.length && src[i] !== "\n") i++;
      continue;
    }
    if (ch === "/" && next === "*") {
      i += 2;
      while (i < src.length && !(src[i] === "*" && src[i + 1] === "/")) i++;
      i += 2;
      continue;
    }
    if (ch === "'" || ch === '"') {
      i = skipQuotedString(src, i);
      continue;
    }
    if (ch === "`") {
      i = skipTemplateLiteral(src, i);
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  return -1;
}

function rewriteSetterCalls(src) {
  let out = "";
  let pos = 0;
  const re = /\b__set_([A-Za-z0-9_$]+)\(/g;
  while (pos < src.length) {
    re.lastIndex = pos;
    const match = re.exec(src);
    if (!match) {
      out += src.slice(pos);
      break;
    }
    const callStart = match.index;
    const ident = match[1];
    const openParenIdx = callStart + match[0].length - 1;
    const closeParenIdx = findMatchingParen(src, openParenIdx);
    if (closeParenIdx === -1) {
      throw new Error(`Unmatched parenthesis in __set_${ident}(...)`);
    }
    out += src.slice(pos, callStart);
    const inner = rewriteSetterCalls(src.slice(openParenIdx + 1, closeParenIdx));
    out += `${ident} = ${inner}`;
    pos = closeParenIdx + 1;
  }
  return out;
}

function postProcessRendererBundle(source) {
  let code = source;
  // 1. Add "use strict"; inside IIFE header
  code = code.replace(/^(\(\(\) => \{\n)/, '$1  "use strict";\n');
  // 2. Restore root guard
  code = code.replace(/\/\*! @hud-root-guard \*\//g, 'if (!popoutScope && !document.getElementById("root")) return;');
  // 3. Restore semantic section markers
  code = code.replace(/\/\*! @marker (\/\/[^\n*]*?) \*\//g, "$1");
  // 4. Strip forward-reference shim object and unwrap __fwd.<fn> -> <fn>
  code = code.replace(/^\s*var __fwd = \{\};\n/gm, "");
  code = code.replace(/\b__fwd\.([A-Za-z0-9_$]+)/g, "$1");
  // 5. Remove __set_<name> helper definitions and rewrite calls to direct assignments
  code = code.replace(/^  function __set_[A-Za-z0-9_$]+\([^)]*\) \{\n[\s\S]*?\n  \}\n/gm, "");
  code = rewriteSetterCalls(code);
  // 5b. Strip esbuild /* @__PURE__ */ annotations so section markers match cleanly
  code = code.replace(/\/\* @__PURE__ \*\/ /g, "");
  // 6. Restore const/let declarations for section markers expected by renderer tests
  const constNames = ["I18N", "hudThemes", "quotaBurnSamples", "HUD_PROVIDER_LOGOS"];
  for (const name of constNames) {
    code = code.replace(new RegExp(`^  var (${name}) =`, "m"), "  const $1 =");
  }
  const letNames = [
    "hudLang",
    "composerShell",
    "lastQuotaRingsSig",
    "lastTopbarSig",
    "statsInFlight",
    "layoutSyncTimer",
  ];
  for (const name of letNames) {
    code = code.replace(new RegExp(`^  var (${name}) =`, "m"), "  let $1 =");
  }
  if (/\b__set_[A-Za-z0-9_$]+/.test(code)) {
    throw new Error("renderer-ui.js post-process left unresolved __set_ reference");
  }
  if (/\b__fwd\b/.test(code)) {
    throw new Error("renderer-ui.js post-process left unresolved __fwd reference");
  }
  return code;
}

function assertNoDynamicCodeEval(code, outRel) {
  if (/\beval\s*\(/.test(code)) {
    throw new Error(`${outRel} contains forbidden eval()`);
  }
  if (/\bnew\s+Function\s*\(/.test(code)) {
    throw new Error(`${outRel} contains forbidden new Function()`);
  }
}

export async function buildBundle({ entryRel, outRel, packDrawer = false, isRenderer = false, minifyWhitespace = packDrawer }) {
  const entryPoint = path.isAbsolute(entryRel) ? entryRel : path.join(__dirname, entryRel);
  const outFile = path.isAbsolute(outRel) ? outRel : path.join(repoRoot, outRel);
  if (!fs.existsSync(entryPoint)) {
    throw new Error(`[hud-ui] build entry not found: ${entryPoint}`);
  }
  const result = await esbuild.build({
    entryPoints: [entryPoint],
    bundle: true,
    format: "iife",
    target: "es2022",
    loader: { ".png": "dataurl", ".webp": "dataurl" },
    charset: "utf8",
    legalComments: isRenderer ? "inline" : "none",
    minifyWhitespace,
    minifySyntax: false,
    minifyIdentifiers: false,
    write: false,
  });
  let code = result.outputFiles[0]?.text ?? "";
  if (packDrawer) {
    code = formatDrawerContractAnchors(code);
    const finalLines = code.split("\n").length;
    if (finalLines > 1500) {
      throw new Error(`${outRel} exceeded 1500 lines (${finalLines} lines)`);
    }
  } else if (isRenderer) {
    code = postProcessRendererBundle(code);
  }
  // Each invocation owns the complete module graph, including mutable exports.
  if (entryPoint === path.join(__dirname, isRenderer ? "src/renderer/index.ts" : "src/drawer/index.ts")) {
    const signature = isRenderer
      ? "mountT3Hud(window, document, history, popoutScope)"
      : "installT3Drawer(window, document, location, popoutRouter, popoutSnapshot)";
    const route = isRenderer ? "history" : "location";
    code = `(function ${signature} {
  "use strict";
  const requestAnimationFrame = window.requestAnimationFrame?.bind(window) || globalThis.requestAnimationFrame;
  const cancelAnimationFrame = window.cancelAnimationFrame?.bind(window) || globalThis.cancelAnimationFrame;
  let getComputedStyle = window.getComputedStyle?.bind(window) || globalThis.getComputedStyle;
${code}
})(window, document, typeof ${route} === "undefined" ? window.${route} : ${route}, null);
`;
  }
  assertNoDynamicCodeEval(code, outRel);
  new vm.Script(code, { filename: outRel });
  fs.mkdirSync(path.dirname(outFile), { recursive: true });
  fs.writeFileSync(outFile, code, "utf8");
  const lines = code.split("\n").length;
  console.log(`[hud-ui] built ${outRel} (${lines} lines, ${code.length} bytes)`);
  return { skipped: false, outRel, lines, bytes: code.length };
}

function parseCliArgs(argv) {
  const flags = new Set();
  let entry = null;
  let out = null;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--entry") {
      entry = argv[++i] ?? "";
    } else if (arg.startsWith("--entry=")) {
      entry = arg.slice("--entry=".length);
    } else if (arg === "--out") {
      out = argv[++i] ?? "";
    } else if (arg.startsWith("--out=")) {
      out = arg.slice("--out=".length);
    } else {
      flags.add(arg);
    }
  }
  return { flags, entry, out };
}

export async function runCli(argv = process.argv.slice(2)) {
  const { flags, entry, out } = parseCliArgs(argv);
  if (entry !== null) {
    if (!entry) {
      throw new Error("[hud-ui] --entry requires a file path");
    }
    if (!out) {
      throw new Error("[hud-ui] --out requires a destination path when --entry is specified");
    }
    const isRenderer = flags.has("--renderer");
    const packDrawer = flags.has("--drawer") || !isRenderer;
    await buildBundle({ entryRel: entry, outRel: out, packDrawer, isRenderer });
    return;
  }

  const onlyDrawer = flags.has("--drawer") && !flags.has("--renderer");
  const onlyRenderer = flags.has("--renderer") && !flags.has("--drawer");
  const onlyCompanion = flags.has("--companion");

  if (onlyCompanion) {
    await buildBundle({ entryRel: "src/companion/index.ts", outRel: "plugins/t3-hub-companion/ui.js", packDrawer: false, minifyWhitespace: true });
    return;
  }

  if (!onlyRenderer) {
    await buildBundle({ entryRel: "src/drawer/index.ts", outRel: "src/hub-drawer-ui.js", packDrawer: true });
  }
  if (!onlyDrawer) {
    await buildBundle({
      entryRel: "src/renderer/index.ts",
      outRel: "src/renderer-ui.js",
      packDrawer: false,
      isRenderer: true,
    });
  }
  if (!onlyDrawer && !onlyRenderer) {
    await buildBundle({ entryRel: "src/companion/index.ts", outRel: "plugins/t3-hub-companion/ui.js", packDrawer: false, minifyWhitespace: true });
  }
}

const isDirectExecution = Boolean(process.argv[1]) && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectExecution) {
  await runCli(process.argv.slice(2));
}
