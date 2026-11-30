"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const source = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");

function sliceBetween(startMarker, endMarker) {
  const a = source.indexOf(startMarker);
  const b = source.indexOf(endMarker, a);
  assert.ok(a >= 0 && b > a, `missing slice ${startMarker} -> ${endMarker}`);
  return source.slice(a, b);
}

test("Antigravity splits Gemini and Claude/GPT pools into two concentric header rings with dual crossed icon", () => {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ")}\n` +
    `this.compute = computeQuotaAndContext; this.markup = hudQuotaRingMarkup; this.rows = renderQuotaRowsHtml; this.burn = recordQuotaBurnEstimate;`,
    ctx
  );

  ctx.live = {
    selectedProvider: "antigravity",
    selectedModel: "gemini-4-neon",
    usage: {
      providers: [
        {
          instanceId: "codex",
          driver: "codex",
          usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", usedPercent: 100, resetsAt: "16h" }] },
        },
        {
          instanceId: "antigravity",
          driver: "antigravity",
          usageLimits: {
            windows: [
              { id: "3p-5h", kind: "fiveHour", label: "Claude & GPT · 5-hour", windowDurationMins: 300, usedPercent: 49, resetsAt: "2h57m" },
              { id: "gem-5h", kind: "fiveHour", label: "Gemini · 5-hour", windowDurationMins: 300, usedPercent: 19, resetsAt: "57m" },
              { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 53, resetsAt: "4.1d" },
              { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 5, resetsAt: "6.8d" },
            ],
          },
        },
        {
          instanceId: "muse",
          driver: "muse",
          usageLimits: {
            windows: [
              { id: "session", kind: "session", label: "Session", windowDurationMins: 300, usedPercent: 2, resetsAt: "8m" },
              { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 65, resetsAt: "35h" },
            ],
          },
        },
      ],
    },
  };

  const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.equal(out.providerQuotas.length, 4, "Codex + AGY Gemini + AGY Claude + Muse = 4 rings");

  const agyGem = out.providerQuotas.find((p) => p.instanceId === "antigravity:gemini");
  const agyClaude = out.providerQuotas.find((p) => p.instanceId === "antigravity:claude");
  assert.ok(agyGem, "Gemini ring exists");
  assert.ok(agyClaude, "Claude/3P ring exists");
  assert.equal(agyGem.weekly.remainingPct, 95);
  assert.equal(agyGem.fiveHour.remainingPct, 81);
  assert.equal(agyClaude.weekly.remainingPct, 47);
  assert.equal(agyClaude.fiveHour.remainingPct, 51);
  assert.equal(agyClaude.logoKey, "antigravity-claude");

  const dualHtml = ctx.markup(agyClaude);
  assert.match(dualHtml, /quota-week-arc/);
  assert.match(dualHtml, /quota-five-arc/);
  assert.match(dualHtml, /is-dual/);
  assert.match(dualHtml, /t3-agy-dual/);
  assert.match(dualHtml, /#d97757/);
});

test("burn rate only estimates after >=5 min span and positive delta, and flags resets cleanly", () => {
  const ctx = vm.createContext({
    escapeHtml: (v) => String(v),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function selectHudFiveHourWindow(")}\n` +
    `${sliceBetween("  function renderQuotaRowsHtml(", "  function formatContextPair(")}\n` +
    `this.burn = recordQuotaBurnEstimate; this.rows = renderQuotaRowsHtml;`,
    ctx
  );

  const t0 = 1_700_000_000_000;
  assert.deepEqual(JSON.parse(JSON.stringify(ctx.burn("agy:3p-5h", 40, t0))), { burnShort: null, justReset: false });
  // Too soon (2 min) -> no invented rate
  assert.deepEqual(JSON.parse(JSON.stringify(ctx.burn("agy:3p-5h", 50, t0 + 2 * 60_000))), { burnShort: null, justReset: false });
  // 10 min later, +10% used (60%/h), 50% remaining -> ~0.8h (~50m)
  const est = JSON.parse(JSON.stringify(ctx.burn("agy:3p-5h", 50, t0 + 10 * 60_000)));
  assert.equal(est.burnShort, "~50m");
  assert.equal(est.justReset, false);

  const html = ctx.rows([{ label: "Claude & GPT · 5-hour", remainingPct: 50, tone: "ok", reset: "2h", burnShort: est.burnShort, justReset: false }]);
  assert.match(html, /约~50m · 2h/);

  // Quota reset jump (>40% drop in usedPercent)
  const reset = JSON.parse(JSON.stringify(ctx.burn("agy:3p-5h", 2, t0 + 15 * 60_000)));
  assert.equal(reset.justReset, true);
  assert.equal(reset.burnShort, null);
});

test("single-ring quota popover card renders only that ring's own windows with outer/inner labels and preserves Muse window duration", () => {
  const ctx = vm.createContext({
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\nthis.card = renderQuotaRingCardHtml;`,
    ctx
  );

  const claudeHtml = ctx.card({
    instanceId: "antigravity:claude",
    providerInstanceId: "antigravity",
    driver: "antigravity-claude",
    logoKey: "antigravity-claude",
    name: "AGY · Claude",
    weekly: { remainingPct: 42, tone: "mid", reset: "4d 6h", burnShort: "~14.5h", justReset: false },
    fiveHour: { remainingPct: 31, tone: "err", reset: "2h 18m", burnShort: "~1.2h", justReset: false },
  });
  assert.match(claudeHtml, /Antigravity · Claude \/ 3P/);
  assert.match(claudeHtml, /双标独立池/);
  assert.match(claudeHtml, /周额度（外圈）/);
  assert.match(claudeHtml, /5 小时（内圈）/);
  assert.match(claudeHtml, /42%/);
  assert.match(claudeHtml, /31%/);
  assert.match(claudeHtml, /偏快 · 约 1\.2h 触顶/);
  assert.match(claudeHtml, /4d 6h 重置/);
  assert.doesNotMatch(claudeHtml, /Codex|Muse|HUD 版本/);

  const museHtml = ctx.card({
    instanceId: "muse",
    driver: "muse",
    name: "Muse",
    weekly: { remainingPct: 35, tone: "mid", reset: "35h", burnShort: null, justReset: false },
    fiveHour: { label: "Session", windowDurationMins: 180, remainingPct: 98, tone: "ok", reset: "8m", burnShort: null, justReset: false },
  });
  assert.match(museHtml, /3 小时（内圈）/, "Preserves Muse reported window duration");
});

test("OpenCode Go uses geometric square-frame logo and Devin non-weekly/ACU windows are retained instead of dropped", () => {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ")}\n` +
    `this.compute = computeQuotaAndContext; this.markup = hudQuotaRingMarkup;`,
    ctx
  );

  ctx.live = {
    selectedProvider: "opencode",
    selectedModel: "opencode-go/beam-free",
    usage: {
      providers: [
        {
          instanceId: "opencode-go",
          driver: "opencode",
          usageLimits: { windows: [{ id: "wk", kind: "weekly", label: "Weekly", usedPercent: 20, resetsAt: "3d" }] },
        },
        {
          instanceId: "acpRegistry_devin",
          driver: "acpRegistry",
          usageLimits: { windows: [{ id: "acu", kind: "monthly", label: "Monthly ACUs", windowDurationMins: 43200, usedPercent: 30, resetsAt: "18d" }] },
        },
      ],
    },
  };

  const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "opencode", tokens: {}, cache: {} })));
  assert.equal(out.providerQuotas.length, 2, "Both OpenCode Go and Devin non-weekly window must appear");
  const oc = out.providerQuotas.find((p) => p.instanceId === "opencode-go");
  const devin = out.providerQuotas.find((p) => p.instanceId === "acpRegistry_devin");
  assert.equal(oc.logoKey, "opencode");
  assert.equal(devin.logoKey, "devin");
  assert.equal(devin.name, "Devin");
  assert.equal(devin.weekly.remainingPct, 70);
  assert.match(ctx.markup(oc), /fill-opacity="0\.3"/, "OpenCode Go uses geometric frame logo SVG");
  assert.match(ctx.markup(devin), /<polygon points="7\.8,1\.4/, "Devin uses authentic 3-hexagon cluster logo SVG");
});

test("externalQuotaProviders merges Devin weekly+daily rings and renders Daily (inner) card label", () => {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
    externalQuotaProviders: [
      {
        instanceId: "acpRegistry_devin",
        driver: "devin",
        displayName: "Devin · Pro",
        usageLimits: {
          windows: [
            { id: "devin-weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 21, resetsAt: "4d" },
            { id: "devin-daily", kind: "daily", label: "Daily", windowDurationMins: 1440, usedPercent: 10, resetsAt: "8h" },
          ],
        },
      },
    ],
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `this.compute = computeQuotaAndContext; this.card = renderQuotaRingCardHtml;`,
    ctx
  );
  ctx.live = { selectedProvider: "antigravity", selectedModel: "gemini-4-neon", usage: { providers: [] } };
  const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.equal(out.providerQuotas.length, 1);
  assert.equal(out.providerQuotas[0].name, "Devin · Pro");
  assert.equal(out.providerQuotas[0].weekly.remainingPct, 79);
  assert.equal(out.providerQuotas[0].fiveHour.remainingPct, 90);
  const html = ctx.card(out.providerQuotas[0]);
  assert.match(html, /Devin · Pro/);
  assert.match(html, /周额度（外圈）/);
  assert.match(html, /日额度（内圈）/);
});

test("AGY manual-only placeholder ring renders dashed neutral track, zh/en tooltips, and manual-only popover card", () => {
  const LOCAL_ENV = "11111111-1111-4111-8111-111111111111";
  const REMOTE_ENV = "22222222-2222-4222-8222-222222222222";
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
    hudLocalQuotaEnvironmentId: LOCAL_ENV,
    externalQuotaProviders: [],
    agyManualState: { canProbe: true, cooldownUntil: null, latched: false, probing: false },
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ")}\n` +
    `this.compute = computeQuotaAndContext; this.markup = hudQuotaRingMarkup; this.card = renderQuotaRingCardHtml;`,
    ctx
  );

  // Local env, no native AGY, no cached AGY, canProbe=true -> placeholder ring even when no other providers exist
  ctx.live = { environmentId: LOCAL_ENV, selectedProvider: "antigravity", selectedModel: "gemini-4-neon", usage: { providers: [] } };
  const localOut = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.equal(localOut.providerQuotas.length, 1);
  const placeholder = localOut.providerQuotas[0];
  assert.equal(placeholder.instanceId, "antigravity:manual");
  assert.equal(placeholder.providerInstanceId, "antigravity");
  assert.equal(placeholder.driver, "antigravity");
  assert.equal(placeholder.logoKey, "antigravity");
  assert.equal(placeholder.name, "AGY");
  assert.equal(placeholder.weekly, null);
  assert.equal(placeholder.fiveHour, null);
  assert.equal(placeholder.manualPlaceholder, true);
  assert.equal(placeholder.manualProbeEligible, true);
  assert.equal(placeholder.checkedAt, null);
  assert.equal(localOut.activeQuotaRingId, "antigravity:manual");

  // Neutral dashed outer ring + AGY logo + zh/en tooltips
  const zhRing = ctx.markup(placeholder);
  assert.match(zhRing, /stroke="color-mix\(in srgb, var\(--hud-fg\) 22%, transparent\)"/);
  assert.match(zhRing, /stroke-dasharray="3 3"/);
  assert.match(zhRing, /data-hud-provider="antigravity:manual"/);
  assert.match(zhRing, /AGY · 仅手动查询（点击手动刷新额度）/);
  assert.doesNotMatch(zhRing, /quota-week-arc|quota-five-arc/);

  const zhCard = ctx.card(placeholder);
  assert.match(zhCard, /Antigravity/);
  assert.match(zhCard, /仅手动查询/);
  assert.match(zhCard, /已关闭后台自动轮询，点击下方按钮手动调用一次官方 \/usage 查询当前额度/);
  assert.match(zhCard, /data-hud-agy-probe="1"/);
  assert.doesNotMatch(zhCard, /data-hud-agy-probe="1"[^>]*disabled/);

  // Probing and cooldown disabled states on placeholder card
  const probingCard = ctx.card({ ...placeholder, probing: true });
  assert.match(probingCard, /data-hud-agy-probe="1"[^>]*disabled/);
  assert.match(probingCard, /查询中…/);
  const cooldownCard = ctx.card({ ...placeholder, cooldownUntil: Date.now() + 4 * 60_000 });
  assert.match(cooldownCard, /data-hud-agy-probe="1"[^>]*disabled/);
  assert.match(cooldownCard, /4 分钟后可刷/);

  // English tooltip and placeholder card
  ctx.hudLang = "en";
  const enRing = ctx.markup(placeholder);
  assert.match(enRing, /AGY · Manual check only \(click to check\)/);
  const enCard = ctx.card(placeholder);
  assert.match(enCard, /Manual Only/);
  assert.match(enCard, /data-hud-agy-probe="1"/);

  // Remote environment must NOT show local manual placeholder
  ctx.hudLang = "zh";
  ctx.live = { environmentId: REMOTE_ENV, selectedProvider: "antigravity", selectedModel: "gemini-4-neon", usage: { providers: [] } };
  const remoteOut = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.equal(remoteOut.providerQuotas.length, 0);

  // Native Fiber AGY takes precedence and marks manualProbeEligible: false
  ctx.live = {
    environmentId: LOCAL_ENV,
    selectedProvider: "antigravity",
    selectedModel: "gemini-4-neon",
    usage: {
      providers: [{
        instanceId: "antigravity",
        driver: "antigravity",
        usageLimits: {
          windows: [
            { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 15 },
          ],
        },
      }],
    },
  };
  const nativeOut = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.equal(nativeOut.providerQuotas.length, 1);
  assert.equal(nativeOut.providerQuotas[0].manualProbeEligible, false);
  assert.equal(nativeOut.providerQuotas[0].manualPlaceholder, undefined);
  assert.doesNotMatch(ctx.card(nativeOut.providerQuotas[0]), /data-hud-agy-probe|t3-qcard-manual-bar/);
});

test("AGY cached manual snapshot attaches footer with relative age, refresh button, probing and cooldown disabled states", () => {
  const LOCAL_ENV = "11111111-1111-4111-8111-111111111111";
  const checkedAt = Date.now() - 5 * 60_000;
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
    hudLocalQuotaEnvironmentId: LOCAL_ENV,
    agyManualState: { canProbe: true, cooldownUntil: null, latched: false, probing: false },
    externalQuotaProviders: [{
      instanceId: "antigravity",
      driver: "antigravity",
      displayName: "AGY",
      usageLimits: {
        checkedAt,
        windows: [
          { id: "gem-5h", kind: "fiveHour", label: "Gemini · 5-hour", windowDurationMins: 300, usedPercent: 20, resetsAt: "2h" },
          { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 10, resetsAt: "5d" },
          { id: "3p-5h", kind: "fiveHour", label: "Claude & GPT · 5-hour", windowDurationMins: 300, usedPercent: 40, resetsAt: "2h" },
          { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 30, resetsAt: "5d" },
        ],
      },
    }],
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `this.compute = computeQuotaAndContext; this.card = renderQuotaRingCardHtml;`,
    ctx
  );

  ctx.live = { environmentId: LOCAL_ENV, selectedProvider: "antigravity", selectedModel: "gemini-4-neon", usage: { providers: [] } };
  const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.equal(out.providerQuotas.length, 2);
  const gem = out.providerQuotas.find((p) => p.instanceId === "antigravity:gemini");
  const claude = out.providerQuotas.find((p) => p.instanceId === "antigravity:claude");
  assert.equal(gem.manualProbeEligible, true);
  assert.equal(claude.manualProbeEligible, true);
  assert.equal(gem.checkedAt, checkedAt);
  assert.equal(claude.checkedAt, checkedAt);
  assert.equal(gem.probing, false);

  const readyHtml = ctx.card(gem);
  assert.match(readyHtml, /t3-qcard-manual-bar/);
  assert.match(readyHtml, /手动快照 · 5 分钟前 · 零后台轮询/);
  assert.match(readyHtml, /data-hud-agy-probe="1">手动刷新</);

  const justNowHtml = ctx.card({ ...gem, checkedAt: Date.now() - 10_000 });
  assert.match(justNowHtml, /手动快照 · 刚刚 · 零后台轮询/);

  const probingHtml = ctx.card({ ...claude, probing: true });
  assert.match(probingHtml, /data-hud-agy-probe="1" disabled>查询中…</);

  const cooldownHtml = ctx.card({ ...claude, cooldownUntil: Date.now() + 3 * 60_000 });
  assert.match(cooldownHtml, /data-hud-agy-probe="1" disabled>3 分钟后可刷</);

  ctx.hudLang = "en";
  const enReadyHtml = ctx.card(gem);
  assert.match(enReadyHtml, /Manual snapshot · 5m ago · No polling/);
  assert.match(enReadyHtml, /data-hud-agy-probe="1">Refresh</);
});

test("AGY manual placeholder and cached snapshot cards render XSS-escaped manualError while keeping retry button enabled", () => {
  const LOCAL_ENV = "11111111-1111-4111-8111-111111111111";
  const checkedAt = Date.now() - 2 * 60_000;
  const xssError = { code: "CLI_FAILED", message: "usage timeout <script>alert(1)</script>" };
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
    hudLocalQuotaEnvironmentId: LOCAL_ENV,
    agyManualState: { canProbe: true, cooldownUntil: null, latched: false, probing: false, lastError: xssError },
    externalQuotaProviders: [],
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `this.compute = computeQuotaAndContext; this.card = renderQuotaRingCardHtml;`,
    ctx
  );

  // Placeholder card shows escaped code + message and keeps button enabled for retry
  ctx.live = { environmentId: LOCAL_ENV, selectedProvider: "antigravity", selectedModel: "gemini-4-neon", usage: { providers: [] } };
  const placeholderOut = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.deepEqual(placeholderOut.providerQuotas[0].manualError, xssError);
  const placeholderHtml = ctx.card(placeholderOut.providerQuotas[0]);
  assert.match(placeholderHtml, /class="t3-qcard-manual-error"/);
  assert.match(placeholderHtml, /CLI_FAILED/);
  assert.match(placeholderHtml, /usage timeout &lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(placeholderHtml, /<script>/);
  assert.match(placeholderHtml, /data-hud-agy-probe="1">手动查询额度</);

  // Cached snapshot card preserves existing quota bars AND shows escaped error + enabled retry button
  ctx.externalQuotaProviders = [{
    instanceId: "antigravity",
    driver: "antigravity",
    displayName: "AGY",
    usageLimits: {
      checkedAt,
      windows: [
        { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 18, resetsAt: "5d" },
      ],
    },
  }];
  const snapshotOut = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "antigravity", tokens: {}, cache: {} })));
  assert.deepEqual(snapshotOut.providerQuotas[0].manualError, xssError);
  const snapshotHtml = ctx.card(snapshotOut.providerQuotas[0]);
  assert.match(snapshotHtml, /82%/, "existing cached quota must remain visible alongside error");
  assert.match(snapshotHtml, /class="t3-qcard-manual-error"/);
  assert.match(snapshotHtml, /CLI_FAILED/);
  assert.match(snapshotHtml, /usage timeout &lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(snapshotHtml, /<script>/);
  assert.match(snapshotHtml, /data-hud-agy-probe="1">手动刷新</);
});

test("hudQuotaRingMarkup inner-ring tooltip dynamically labels Devin daily and Muse non-5h windows instead of hardcoding 5-hour", () => {
  const ctx = vm.createContext({
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ")}\n` +
    `this.markup = hudQuotaRingMarkup;`,
    ctx
  );

  const devinRing = {
    instanceId: "acpRegistry_devin",
    driver: "devin",
    logoKey: "devin",
    name: "Devin",
    weekly: { kind: "weekly", label: "Weekly", windowDurationMins: 10080, remainingPct: 79, tone: "ok", reset: "4d" },
    fiveHour: { kind: "daily", label: "Daily", windowDurationMins: 1440, remainingPct: 90, tone: "ok", reset: "8h" },
  };
  const muse3hRing = {
    instanceId: "muse",
    driver: "muse",
    logoKey: "muse",
    name: "Muse",
    weekly: { kind: "weekly", label: "Weekly", windowDurationMins: 10080, remainingPct: 35, tone: "mid", reset: "35h" },
    fiveHour: { kind: "session", label: "Session", windowDurationMins: 180, remainingPct: 98, tone: "ok", reset: "8m" },
  };
  const standard5hRing = {
    instanceId: "codex",
    driver: "codex",
    logoKey: "codex",
    name: "Codex",
    weekly: { kind: "weekly", label: "Weekly", windowDurationMins: 10080, remainingPct: 60, tone: "ok", reset: "3d" },
    fiveHour: { kind: "fiveHour", label: "5-hour", windowDurationMins: 300, remainingPct: 80, tone: "ok", reset: "2h" },
  };

  const devinZh = ctx.markup(devinRing);
  assert.match(devinZh, /title="[^"]*日额度（内圈）: 90% 剩余/);
  assert.match(devinZh, /aria-label="[^"]*日额度（内圈）: 90% 剩余/);
  assert.doesNotMatch(devinZh, /5 小时额度（内圈）/);

  const museZh = ctx.markup(muse3hRing);
  assert.match(museZh, /title="[^"]*3 小时额度（内圈）: 98% 剩余/);
  assert.match(museZh, /aria-label="[^"]*3 小时额度（内圈）: 98% 剩余/);
  assert.doesNotMatch(museZh, /5 小时额度（内圈）/);

  const codexZh = ctx.markup(standard5hRing);
  assert.match(codexZh, /title="[^"]*5 小时额度（内圈）: 80% 剩余/);

  ctx.hudLang = "en";
  const devinEn = ctx.markup(devinRing);
  assert.match(devinEn, /title="[^"]*Daily quota \(inner\): 90% remaining/);
  assert.doesNotMatch(devinEn, /5-hour quota \(inner\)/);

  const museEn = ctx.markup(muse3hRing);
  assert.match(museEn, /title="[^"]*3h quota \(inner\): 98% remaining/);
  assert.doesNotMatch(museEn, /5-hour quota \(inner\)/);

  const codexEn = ctx.markup(standard5hRing);
  assert.match(codexEn, /title="[^"]*5-hour quota \(inner\): 80% remaining/);
});
