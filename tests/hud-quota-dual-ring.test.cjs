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
  assert.equal(devin.monthly.remainingPct, 70, "pure monthly ACU window is extracted as monthly, not misfiled as weekly");
  assert.equal(devin.weekly, null);
  assert.equal(devin.fiveHour, null);
  assert.match(ctx.markup(devin), /quota-month-arc/);
  assert.match(ctx.markup(devin), /quota-month-arc[^"]*quota-outer-arc/, "single monthly ring is the outer ring");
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

function circleTagWithClass(html, classRe) {
  const m = html.match(new RegExp(`<circle[^>]*class="[^"]*${classRe}[^"]*"[^>]*/>`));
  return m ? m[0] : "";
}

test("triple-ring: monthly+weekly+fiveHour renders 3 concentric arcs with outer on month and triple card", () => {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ")}\n` +
    `this.compute = computeQuotaAndContext; this.markup = hudQuotaRingMarkup; this.card = renderQuotaRingCardHtml; this.isMonthly = isMonthlyWindow;`,
    ctx
  );

  // isMonthlyWindow boundaries
  assert.equal(ctx.isMonthly({ kind: "monthly", id: "x", label: "X" }), true);
  assert.equal(ctx.isMonthly({ kind: "credits", id: "m", label: "M", windowDurationMins: 28 * 1440 }), true);
  assert.equal(ctx.isMonthly({ kind: "credits", id: "m", label: "M", windowDurationMins: 30 * 1440 }), true);
  assert.equal(ctx.isMonthly({ kind: "weekly", id: "wk", label: "Weekly", windowDurationMins: 7 * 1440 }), false);
  assert.equal(ctx.isMonthly({ kind: "fiveHour", id: "5h", label: "5-hour", windowDurationMins: 300 }), false);
  assert.equal(ctx.isMonthly({ kind: "credits", id: "m", label: "M", windowDurationMins: 27 * 1440 }), false);
  assert.equal(ctx.isMonthly({ kind: "credits", id: "m", label: "Monthly credits", windowDurationMins: null }), true);
  assert.equal(ctx.isMonthly({ kind: "credits", id: "month-cap", label: "Cap", windowDurationMins: null }), true);
  assert.equal(ctx.isMonthly({ kind: "credits", id: "cap", label: "月额度", windowDurationMins: null }), true);
  assert.equal(ctx.isMonthly({ kind: "credits", id: "m", label: "M", windowDurationMins: "43200" }), false, "string duration must not count as monthly");
  // Note1: 结构化 kind / windowDurationMins 优先于标签文本，含日期/「月付」字样不误判月窗口
  assert.equal(ctx.isMonthly({ kind: "weekly", id: "month-wk", label: "本周（12月16日重置）", windowDurationMins: 10080 }), false, "10080m 本周窗口不因日期里的「月」字判月");
  assert.equal(ctx.isMonthly({ kind: "fiveHour", id: "month-5h", label: "月付 · 5 小时", windowDurationMins: 300 }), false, "300m 五小时窗口不因「月付」判月");
  assert.equal(ctx.isMonthly({ id: "month-5h", label: "月付 · 5 小时", windowDurationMins: 300 }), false, "无 kind 时 300m 亦优先于标签判非月");
  assert.equal(ctx.isMonthly({ kind: "daily", id: "month-day", label: "月度日额度", windowDurationMins: 1440 }), false, "1440m 日窗口不判月");
  assert.equal(ctx.isMonthly({ kind: "credits", id: "month-5h", label: "月度 5 小时", windowDurationMins: 300 }), false, "credits + 300m 不判月");

  ctx.live = {
    selectedProvider: "opencode",
    selectedModel: "claude-sonnet",
    usage: {
      providers: [
        {
          instanceId: "opencode-go",
          driver: "opencode",
          usageLimits: {
            windows: [
              { id: "mo", kind: "monthly", label: "Monthly", windowDurationMins: 43200, usedPercent: 40, resetsAt: "18d" },
              { id: "wk", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 25, resetsAt: "3d" },
              { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 10, resetsAt: "2h" },
            ],
          },
        },
        {
          instanceId: "codex",
          driver: "codex",
          usageLimits: {
            windows: [
              { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 40, resetsAt: "3d" },
              { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 20, resetsAt: "1h" },
            ],
          },
        },
      ],
    },
  };
  const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "opencode", tokens: {}, cache: {} })));
  const oc = out.providerQuotas.find((p) => p.instanceId === "opencode-go");
  assert.ok(oc, "OpenCode Go ring exists");
  assert.equal(oc.monthly.remainingPct, 60);
  assert.equal(oc.weekly.remainingPct, 75);
  assert.equal(oc.fiveHour.remainingPct, 90);

  const triple = ctx.markup(oc);
  assert.match(triple, /is-triple/);
  assert.match(triple, /viewBox="0 0 36 36"/);
  const monthArc = circleTagWithClass(triple, "quota-month-arc");
  const weekArc = circleTagWithClass(triple, "quota-week-arc");
  const fiveArc = circleTagWithClass(triple, "quota-five-arc");
  assert.ok(monthArc && weekArc && fiveArc, "all three arcs rendered");
  assert.match(monthArc, /quota-outer-arc/);
  assert.match(monthArc, /r="15\.2"/);
  assert.doesNotMatch(weekArc, /quota-outer-arc/);
  assert.match(weekArc, /r="12\.1"/);
  assert.doesNotMatch(fiveArc, /quota-outer-arc/);
  assert.match(fiveArc, /r="9"/);
  assert.match(triple, /quota-outer-track/);
  assert.match(triple, /月额度（外圈）: 60% 剩余/);
  assert.match(triple, /周额度（中圈）: 75% 剩余/);
  assert.match(triple, /5 小时额度（内圈）: 90% 剩余/);

  const card = ctx.card(oc);
  assert.match(card, /三环额度/);
  assert.match(card, /月额度（外圈）/);
  assert.match(card, /周额度（中圈）/);
  assert.match(card, /5 小时（内圈）/);
  assert.match(card, /60%/);
  assert.match(card, /75%/);
  assert.match(card, /90%/);

  // Dual ring without monthly keeps existing geometry and outer on weekly
  const codex = out.providerQuotas.find((p) => p.instanceId === "codex");
  assert.equal(codex.monthly, null);
  const dual = ctx.markup(codex);
  assert.match(dual, /viewBox="0 0 32 32"/);
  assert.doesNotMatch(dual, /is-triple/);
  assert.doesNotMatch(dual, /quota-month-arc/);
  const dualWeek = circleTagWithClass(dual, "quota-week-arc");
  const dualFive = circleTagWithClass(dual, "quota-five-arc");
  assert.match(dualWeek, /quota-outer-arc/);
  assert.match(dualWeek, /r="13\.5"/);
  assert.doesNotMatch(dualFive, /quota-outer-arc/);
  assert.match(dualFive, /r="9\.5"/);
  const dualCard = ctx.card(codex);
  assert.match(dualCard, /双环额度/);
  assert.match(dualCard, /周额度（外圈）/);
  assert.match(dualCard, /5 小时（内圈）/);

  ctx.hudLang = "en";
  assert.match(ctx.card(oc), /Triple Ring/);
  assert.match(ctx.card(oc), /Monthly \(outer\)/);
  assert.match(ctx.card(oc), /Weekly \(middle\)/);
  assert.match(ctx.card(oc), /5-hour \(inner\)/);
  assert.match(ctx.card(codex), /Dual Ring/);

  // Note3: 仅单圈（仅 5h）时卡片与标题不得误称「内圈」
  const singleFive = { instanceId: "codex", driver: "codex", logoKey: "codex", name: "Codex", monthly: null, weekly: null, fiveHour: { kind: "fiveHour", label: "5-hour", windowDurationMins: 300, remainingPct: 80, tone: "ok", reset: "2h", burnShort: null, justReset: false } };
  ctx.hudLang = "zh";
  assert.doesNotMatch(ctx.card(singleFive), /内圈/, "单圈卡片不称内圈");
  assert.doesNotMatch(ctx.markup(singleFive), /内圈/, "单圈标题不称内圈");
  assert.match(ctx.card(singleFive), /5 小时/);
  ctx.hudLang = "en";
  assert.doesNotMatch(ctx.card(singleFive), /\(inner\)/i, "single-ring card must not say inner");
  assert.doesNotMatch(ctx.markup(singleFive), /\(inner\)/i, "single-ring title must not say inner");
  assert.match(ctx.card(singleFive), /5-hour/);
});

test("running mapping: AGY Gemini vs Claude pools, opencode-go/* and muse/* model routing, idle and subagents", () => {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `this.compute = computeQuotaAndContext;`,
    ctx
  );
  const baseProviders = [
    {
      instanceId: "codex",
      driver: "codex",
      usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10 }, { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 10 }] },
    },
    {
      instanceId: "antigravity",
      driver: "antigravity",
      usageLimits: {
        windows: [
          { id: "3p-5h", kind: "fiveHour", label: "Claude & GPT · 5-hour", windowDurationMins: 300, usedPercent: 49 },
          { id: "gem-5h", kind: "fiveHour", label: "Gemini · 5-hour", windowDurationMins: 300, usedPercent: 19 },
          { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 53 },
          { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 5 },
        ],
      },
    },
    {
      instanceId: "muse",
      driver: "muse",
      usageLimits: { windows: [{ id: "session", kind: "session", label: "Session", windowDurationMins: 300, usedPercent: 2 }, { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 65 }] },
    },
    {
      instanceId: "opencode-go",
      driver: "opencode",
      usageLimits: { windows: [{ id: "wk", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 20 }, { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 5 }] },
    },
  ];
  const computeRunning = (live, stats) => {
    ctx.live = live;
    const out = JSON.parse(JSON.stringify(ctx.compute(stats)));
    return out.runningQuotaRingIds || [];
  };
  const statsFor = (provider, extra = {}) => ({ ok: true, provider, tokens: {}, cache: {}, ...extra });

  // AGY Gemini model lights only the Gemini pool ring
  let running = computeRunning(
    { selectedProvider: "antigravity", selectedModel: "gemini-4-neon", usage: { providers: baseProviders } },
    statsFor("antigravity", { isRunning: true })
  );
  assert.deepEqual(running, ["antigravity:gemini"]);

  // AGY Claude/GPT model lights only the Claude pool ring
  running = computeRunning(
    { selectedProvider: "antigravity", selectedModel: "claude-sonnet-4", usage: { providers: baseProviders } },
    statsFor("antigravity", { isRunning: true })
  );
  assert.deepEqual(running, ["antigravity:claude"]);

  running = computeRunning(
    { selectedProvider: "antigravity", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("antigravity", { isRunning: true })
  );
  assert.deepEqual(running, ["antigravity:claude"]);

  // Claude Code host running an opencode-go/* model lights OpenCode Go
  running = computeRunning(
    { selectedProvider: "claudeagent", selectedModel: "opencode-go/beam-free", usage: { providers: baseProviders } },
    statsFor("claudeagent", { isRunning: true })
  );
  assert.deepEqual(running, ["opencode-go"]);

  // Claude Code host running a muse/* model lights Muse
  running = computeRunning(
    { selectedProvider: "claudeagent", selectedModel: "muse/ember-1.1", usage: { providers: baseProviders } },
    statsFor("claudeagent", { isRunning: true })
  );
  assert.deepEqual(running, ["muse"]);

  // Direct codex provider
  running = computeRunning(
    { selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("codex", { isRunning: true })
  );
  assert.deepEqual(running, ["codex"]);

  // Idle main thread lights nothing (no Fiber document in this VM)
  running = computeRunning(
    { selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("codex", { isRunning: false })
  );
  assert.deepEqual(running, []);

  // Running subagent with its own driver lights that ring even when main is idle
  running = computeRunning(
    { selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("codex", { isRunning: false, subagents: [{ status: "running", driver: "muse", completedAt: null }] })
  );
  assert.deepEqual(running, ["muse"]);

  // Completed subagent does not light a ring
  running = computeRunning(
    { selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("codex", { isRunning: false, subagents: [{ status: "running", driver: "muse", completedAt: "2026-01-01T00:00:00Z" }] })
  );
  assert.deepEqual(running, []);

  // B4: stats.taskRuntime.mainRunning 为 boolean 时主线程以它为准，子代理运行不误亮主模型
  running = computeRunning(
    { selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("codex", { isRunning: true, taskRuntime: { isRunning: true, mainRunning: false, activeSubagentCount: 1 }, subagents: [{ status: "running", driver: "muse", completedAt: null }] })
  );
  assert.deepEqual(running, ["muse"], "mainRunning=false 时仅返回 muse 子代理，不返回 codex 主环");

  running = computeRunning(
    { selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("codex", { isRunning: true, taskRuntime: { isRunning: true, mainRunning: false, activeSubagentCount: 1 } })
  );
  assert.deepEqual(running, [], "mainRunning=false 且无子代理明细时主环不亮");

  running = computeRunning(
    { selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers: baseProviders } },
    statsFor("codex", { isRunning: false, taskRuntime: { isRunning: true, mainRunning: true, activeSubagentCount: 0 } })
  );
  assert.deepEqual(running, ["codex"], "mainRunning=true 时主环亮（不被 isRunning=false 误关）");
});

test("running mapping: Fiber sidebar threads (runtime/latestRun/remoteWorking) light their provider rings", () => {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `this.compute = computeQuotaAndContext;`,
    ctx
  );
  const providers = [
    {
      instanceId: "codex",
      driver: "codex",
      usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10 }] },
    },
    {
      instanceId: "antigravity",
      driver: "antigravity",
      usageLimits: {
        windows: [
          { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 5 },
          { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 53 },
        ],
      },
    },
    {
      instanceId: "muse",
      driver: "muse",
      usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10 }] },
    },
  ];
  const fiber = {
    child: {
      memoizedProps: {
        // 父级 props 单独出现 provider/model/status/runtime 子对象绝不作为独立任务（B3）
        providerInstanceId: "muse",
        status: "running",
        runtime: { status: "running", provider: "muse" },
        threads: [
          { id: "t1", environmentId: "env-a", providerInstanceId: "codex", modelSelection: { model: "gpt-5-codex" }, runtime: { status: "running" } },
          { id: "t2", environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "gemini-3-pro" }, latestRun: { status: "running" } },
          { id: "t3", environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet" }, latestRun: { status: "completed" }, remoteWorking: false },
          { id: "t4", environmentId: "env-a", providerInstanceId: "codex", runtime: { status: "completed" } },
          // 已删除 / 已归档 / 其他环境 / 不完整线程对象必须过滤（B3 + Note2 同环境）
          { id: "t5", environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet" }, runtime: { status: "running" }, deletedAt: "2026-01-01T00:00:00Z" },
          { id: "t6", environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet" }, runtime: { status: "running" }, archivedAt: "2026-01-01T00:00:00Z" },
          { id: "t7", environmentId: "env-other", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet" }, runtime: { status: "running" } },
          { environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet" }, runtime: { status: "running" } },
        ],
      },
    },
  };
  // 旧 alternate 容器：child 持有过期线程，只有 stateNode.current 指向已提交树（Note2 只读已提交树）
  const staleContainer = {
    stateNode: { current: fiber },
    child: {
      memoizedProps: {
        threads: [{ id: "stale", environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet" }, runtime: { status: "running" } }],
      },
    },
  };
  const host = { "__reactContainer$fixture": staleContainer };
  ctx.document = { getElementById: (id) => (id === "root" ? host : null) };
  ctx.live = { environmentId: "env-a", selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers } };
  const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "codex", isRunning: false, tokens: {}, cache: {} })));
  assert.ok((out.runningQuotaRingIds || []).includes("codex"), "Fiber runtime.status=running lights codex");
  assert.ok((out.runningQuotaRingIds || []).includes("antigravity:gemini"), "Fiber latestRun.status=running lights AGY Gemini pool");
  assert.ok(!(out.runningQuotaRingIds || []).includes("antigravity:claude"), "父 props/已删/已归档/其他环境/旧树/不完整线程均不亮 AGY Claude 池");
  assert.ok(!(out.runningQuotaRingIds || []).includes("muse"), "父级无模型 props 与嵌套 runtime 子对象绝不单独入队亮 Muse");
});

test("B3 Fiber routing table: complete threads only light exactly their own ring (AGY Claude / muse / opencode-go)", () => {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => v || null,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `this.compute = computeQuotaAndContext;`,
    ctx
  );
  const providers = [
    { instanceId: "codex", driver: "codex", usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10 }] } },
    {
      instanceId: "antigravity",
      driver: "antigravity",
      usageLimits: {
        windows: [
          { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 5 },
          { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 53 },
        ],
      },
    },
    { instanceId: "muse", driver: "muse", usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10 }] } },
    { instanceId: "opencode-go", driver: "opencode", usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10 }] } },
    { instanceId: "claudeagent", driver: "claudeagent", usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10 }] } },
  ];
  const runningForFiberThreads = (threads, decoyProps = {}) => {
    const committed = { child: { memoizedProps: { ...decoyProps, threads } } };
    const container = { stateNode: { current: committed }, child: { memoizedProps: { threads: [{ id: "stale", environmentId: "env-a", providerInstanceId: "codex", modelSelection: { model: "gpt-5-codex" }, runtime: { status: "running" } }] } } };
    const host = { "__reactContainer$fixture": container };
    ctx.document = { getElementById: (id) => (id === "root" ? host : null) };
    ctx.live = { environmentId: "env-a", selectedProvider: "codex", selectedModel: "gpt-5-codex", usage: { providers } };
    const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "codex", isRunning: false, tokens: {}, cache: {} })));
    return out.runningQuotaRingIds || [];
  };

  // AGY Claude 线程：嵌套 runtime 子对象与父 props 里的 Gemini 模型绝不双亮
  assert.deepEqual(
    runningForFiberThreads(
      [{ id: "agy-claude", environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet-4" }, runtime: { status: "running" } }],
      { providerInstanceId: "antigravity", modelSelection: { model: "gemini-4-neon" }, status: "running" },
    ),
    ["antigravity:claude"],
    "AGY Claude 仅亮 Claude 池，不亮 Gemini",
  );
  // ClaudeAgent muse/ember：仅亮 Muse，不亮宿主 ClaudeAgent
  assert.deepEqual(
    runningForFiberThreads(
      [{ id: "cc-muse", environmentId: "env-a", providerInstanceId: "claudeagent", modelSelection: { model: "muse/ember-1.1" }, latestRun: { status: "running" } }],
      { providerInstanceId: "claudeagent", modelSelection: { model: "claude-sonnet-4" }, status: "running" },
    ),
    ["muse"],
    "ClaudeAgent muse/ember 仅亮 Muse",
  );
  // ClaudeAgent opencode-go/kimi：仅亮 OpenCode Go，不亮宿主 ClaudeAgent
  assert.deepEqual(
    runningForFiberThreads(
      [{ id: "cc-ocg", environmentId: "env-a", providerInstanceId: "claudeagent", modelSelection: { model: "opencode-go/kimi-k2" }, runtime: { status: "running" } }],
      { providerInstanceId: "claudeagent", modelSelection: { model: "claude-sonnet-4" }, status: "running" },
    ),
    ["opencode-go"],
    "ClaudeAgent opencode-go/kimi 仅亮 OpenCode Go",
  );
  // 已归档线程绕过过滤不得亮环
  assert.deepEqual(
    runningForFiberThreads(
      [{ id: "arch", environmentId: "env-a", providerInstanceId: "antigravity", modelSelection: { model: "claude-sonnet-4" }, runtime: { status: "running" }, archivedAt: "2026-01-01T00:00:00Z" }],
    ),
    [],
    "archivedAt 线程不亮环",
  );
});

test("renderQuotaRing sets data-hud-quota-running=true only on running rings and removes it when idle", () => {
  function mockButton() {
    const attrs = new Map();
    return {
      attrs,
      setAttribute: (k, v) => attrs.set(k, String(v)),
      getAttribute: (k) => (attrs.has(k) ? attrs.get(k) : null),
      removeAttribute: (k) => attrs.delete(k),
      toggleAttribute: (k, on) => { if (on) attrs.set(k, ""); else attrs.delete(k); },
      hasAttribute: (k) => attrs.has(k),
      focus() {},
    };
  }
  const buttons = [mockButton(), mockButton()];
  const quotaRingsMock = { children: buttons, contains: () => false, innerHTML: "" };
  const ctx = vm.createContext({
    document: { activeElement: null },
    quotaRings: quotaRingsMock,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  // src/renderer/stats-render.ts")}\n` +
    `this.render = renderQuotaRing; this.markup = hudQuotaRingMarkup;`,
    ctx
  );
  const win = (pct) => ({ kind: "weekly", label: "Weekly", windowDurationMins: 10080, remainingPct: pct, tone: "ok", reset: "3d" });
  const five = (pct) => ({ kind: "fiveHour", label: "5-hour", windowDurationMins: 300, remainingPct: pct, tone: "ok", reset: "2h" });
  const providers = [
    { instanceId: "codex", driver: "codex", logoKey: "codex", name: "Codex", weekly: win(60), fiveHour: five(80) },
    { instanceId: "muse", driver: "muse", logoKey: "muse", name: "Muse", weekly: win(50), fiveHour: five(70) },
  ];
  ctx.render(providers, "codex", ["muse"]);
  assert.equal(buttons[0].getAttribute("data-hud-quota-running"), null, "idle ring carries no running attribute");
  assert.equal(buttons[1].getAttribute("data-hud-quota-running"), "true");
  assert.match(quotaRingsMock.innerHTML, /data-hud-quota-running="true"/, "markup bakes running attribute for the running ring");
  ctx.render(providers, "codex", []);
  assert.equal(buttons[1].getAttribute("data-hud-quota-running"), null, "running attribute removed when idle");
  ctx.render(providers, "codex");
  assert.equal(buttons[0].getAttribute("data-hud-quota-running"), null, "omitted third arg stays backward compatible and idle");
});

test("running CSS contract: only outer ring thickens, glass + breathe, reduced-motion off, no banned blues in styles-core", () => {
  const bundle = source;
  const stylesCore = fs.readFileSync(path.join(__dirname, "../hud-ui/src/renderer/styles-core.ts"), "utf8");
  assert.match(bundle, /\.t3-hud-quota-ring\[data-hud-quota-running="true"\][^{]*\{[^}]*backdrop-filter:\s*blur\(12px\)\s*saturate\(170%\)/);
  assert.match(bundle, /-webkit-backdrop-filter:\s*blur\(12px\)\s*saturate\(170%\)/);
  assert.match(bundle, /\.t3-hud-quota-ring\[data-hud-quota-running="true"\] \.quota-outer-arc,\s*\.t3-hud-quota-ring\[data-hud-quota-running="true"\] \.quota-outer-track \{ stroke-width: 3\.1; \}/);
  assert.match(bundle, /\.t3-hud-quota-ring\.is-triple\[data-hud-quota-running="true"\] \.quota-outer-arc,\s*\.t3-hud-quota-ring\.is-triple\[data-hud-quota-running="true"\] \.quota-outer-track \{ stroke-width: 2\.7; \}/);
  assert.match(bundle, /transition:[^;]*stroke-width \.24s ease/);
  assert.match(bundle, /@keyframes t3-hud-quota-breathe/);
  assert.match(bundle, /animation: t3-hud-quota-breathe 2\.2s ease-in-out infinite/);
  assert.match(bundle, /@media \(prefers-reduced-motion: reduce\) \{[\s\S]*?\.t3-hud-quota-ring\[data-hud-quota-running="true"\] \{ animation: none !important; \}/);
  // Inner/middle arcs must never be thickened by the running state
  assert.doesNotMatch(bundle, /\[data-hud-quota-running="true"\][^{]*\.quota-(five|week)-arc[^{]*\{ stroke-width/);
  // Idle rings stay frameless and transparent
  assert.match(bundle, /\.t3-hud-quota-ring \{[^}]*background: transparent;[^}]*backdrop-filter: none;/);
  const bannedBlueRe = /#(?:2563eb|3980f6|3b82f6|1d4ed8|eff6ff|dbeafe|bfdbfe|60a5fa|93c5fd|dbe4f0|f1f6ff|c8dcff)\b/i;
  assert.doesNotMatch(stylesCore, bannedBlueRe, "styles-core must not introduce banned blue hexes");
});

function runningQuotaFixture(environmentId = "env-a") {
  const providers = ["muse", "codex", "antigravity"].map(driver => ({
    instanceId: driver, driver, usageLimits: {
      windows: (driver === "antigravity" ? ["Gemini · Weekly", "Claude & GPT · Weekly"] : ["Weekly"])
        .map((label, i) => ({ id: "wk-" + i, kind: "weekly", label, windowDurationMins: 10080, usedPercent: 10 })),
    },
  }));
  const live = { environmentId, usage: { providers }, selectedProvider: "codex", selectedModel: "gpt-5-codex" };
  const ctx = vm.createContext({ readLiveT3State: () => live, formatResetShort: () => "", hudLang: "zh" });
  vm.runInContext(
    sliceBetween("  function toEpochMs(", "  // src/renderer/backend-rpc.ts") +
    sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair("), ctx);
  return {
    ctx, live,
    running: stats => Array.from(ctx.computeQuotaAndContext(stats).runningQuotaRingIds),
    fiber: thread => {
      const current = { child: { memoizedProps: { threads: [thread] } } };
      ctx.document = { getElementById: () => ({ __reactContainer$app: { stateNode: { current } } }) };
      return Array.from(ctx.computeQuotaAndContext({ ok: true, isRunning: false, tokens: {}, cache: {} }).runningQuotaRingIds);
    },
  };
}

for (const [name, fields, expected] of [["Codex", { driver: "codex" }, ["codex"]], ["unknown", {}, []]]) {
  test("B4 idle Muse main never supplies model or provider to child with " + name + " driver", () => {
    const { live, running } = runningQuotaFixture();
    live.selectedModel = "muse/ember-1.1";
    live.selectedProvider = "claudeagent";
    assert.deepEqual(running({ ok: true, tokens: {}, cache: {}, isRunning: true, taskRuntime: { mainRunning: false, activeSubagentCount: 1 },
      subagents: [{ status: "running", ...fields }] }), expected);
  });
}

test("B4 actual remote projection and local fallback retain the child platform through quota computation", () => {
  const { ctx, running } = runningQuotaFixture();
  for (const fields of [{ driver: "muse" }, { driver: "claudeagent", model: "muse/ember-1.1", provider: "claudeagent", providerInstanceId: "cc-1" }]) {
    const payload = ctx.buildProjectionPayload({
      thread: { id: "main", modelSelection: { provider: "codex", model: "gpt-5-codex" } },
      providerTurns: [], subagents: [{ childThreadId: "child", status: "running", ...fields }],
    }, "env-a");
    const stats = ctx.buildLocalProjectionFallback(payload);
    assert.equal(stats.taskRuntime.mainRunning, false);
    assert.equal(stats.taskRuntime.activeSubagentCount, 1);
    assert.deepEqual(running(stats), ["muse"]);
    for (const [key, value] of Object.entries(fields)) assert.equal(stats.subagents[0][key], value);
  }
});

for (const field of ["provider", "instanceId", "driver", "providerInstanceId"]) {
  test("B3 explicit modelSelection." + field + " beats AGY GPT pool inference", () => {
    const { fiber } = runningQuotaFixture();
    const thread = { id: "t", environmentId: "env-a", latestRun: { status: "running" }, modelSelection: { model: "gpt-5-codex" } };
    assert.deepEqual(fiber({ ...thread, modelSelection: { ...thread.modelSelection, [field]: "codex" } }), ["codex"]);
    if (field !== "instanceId") assert.deepEqual(fiber({ ...thread, [field]: "codex" }), ["codex"]);
  });
}

test("B3 unknown local environment cannot scan remote Fiber threads", () => {
  const { fiber, ctx } = runningQuotaFixture("");
  const remote = { id: "t", environmentId: "remote", providerInstanceId: "muse", latestRun: { status: "running" } };
  assert.deepEqual(fiber(remote), []);
  ctx.hudLocalQuotaEnvironmentId = "local";
  assert.deepEqual(fiber(remote), []);
  assert.deepEqual(fiber({ ...remote, environmentId: "local" }), ["muse"]);
});

// ---------- T3 Code 0.1.17: Fiber provider catalog restoration feeds header quota rings ----------

function catalogProviders017() {
  return [
    {
      instanceId: "codex",
      driver: "codex",
      displayName: "Codex",
      auth: { email: "private@example.com", workspaceId: "workspace-secret" },
      models: [{ id: "gpt-5-codex" }],
      usageLimits: {
        checkedAt: "2026-12-19T00:00:00.000Z",
        windows: [
          { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 21, resetsAt: "3d" },
        ],
      },
    },
    {
      instanceId: "antigravity",
      driver: "antigravity",
      displayName: "AGY",
      auth: { email: "agy@example.com" },
      usageLimits: {
        windows: [
          { id: "3p-5h", kind: "fiveHour", label: "Claude & GPT · 5-hour", windowDurationMins: 300, usedPercent: 49, resetsAt: "2h" },
          { id: "gem-5h", kind: "fiveHour", label: "Gemini · 5-hour", windowDurationMins: 300, usedPercent: 19, resetsAt: "57m" },
          { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 53, resetsAt: "4.1d" },
          { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 5, resetsAt: "6.8d" },
        ],
      },
    },
  ];
}

function catalogFixtureTree(env, tid, providers, usage) {
  const owner = {
    memoizedProps: {
      environmentId: env,
      threadId: tid,
      isServerThread: true,
      selectedModel: "gpt-5-codex",
      selectedProvider: "codex",
      usage,
    },
  };
  const catalogNode = { memoizedProps: { environmentId: env, providers } };
  catalogNode.sibling = owner;
  return { child: catalogNode };
}

function catalogHarness({ env, tid, rootFiber, externalQuotaProviders = [] }) {
  const route = "/" + encodeURIComponent(env) + "/" + encodeURIComponent(tid);
  const ctx = vm.createContext({
    window: { location: { pathname: route } },
    document: { getElementById: () => ({ __reactContainer$fixture: { stateNode: { current: rootFiber } } }) },
    getRouteHint: () => route,
    formatResetShort: (v) => (v ? String(v) : ""),
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
    hudLocalQuotaEnvironmentId: env,
    externalQuotaProviders,
    agyManualState: { canProbe: true, cooldownUntil: null, latched: false, probing: false, lastError: null },
    providerCatalogCache: new WeakMap(),
  });
  const fn = (name) => {
    const match = source.match(new RegExp("  function " + name + "\\([^]*?\\n  \\}"));
    assert.ok(match, `missing bundled function ${name}`);
    return match[0];
  };
  vm.runInContext(
    [
      fn("getHudReactRoot"),
      fn("extractEnvironmentIdFromRouteHint"),
      fn("sanitizeProviderCatalog"),
      fn("readLiveT3State"),
      sliceBetween("  function toEpochMs(", "  // src/renderer/backend-rpc.ts"),
      sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair("),
      "this.readLive = readLiveT3State;",
      "this.readProviders = readHudQuotaProviders;",
      "this.compute = computeQuotaAndContext;",
    ].join("\n"),
    ctx
  );
  return ctx;
}

function frozenUsage017() {
  return Object.freeze({
    providerInstanceId: "codex",
    model: "gpt-5-codex",
    sources: Object.freeze([]),
    contextWindow: Object.freeze({ usedTokens: 12000, maxTokens: 200000, updatedAt: "2026-12-19T00:00:00.000Z" }),
  });
}

test("T3 0.1.17 Fiber catalog restores Codex and dual AGY rings and suppresses a 13-day-old manual AGY snapshot", () => {
  const env = "remote:west";
  const tid = "catalog-thread";
  const staleAt = Date.now() - 13 * 24 * 60 * 60_000;
  const staleManualAgy = [{
    instanceId: "antigravity",
    driver: "antigravity",
    displayName: "AGY Stale Manual",
    checkedAt: staleAt,
    usageLimits: {
      checkedAt: staleAt,
      windows: [
        { id: "3p-5h", kind: "fiveHour", label: "Claude & GPT · 5-hour", windowDurationMins: 300, usedPercent: 99, resetsAt: "59m" },
        { id: "gem-5h", kind: "fiveHour", label: "Gemini · 5-hour", windowDurationMins: 300, usedPercent: 99, resetsAt: "59m" },
        { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 99, resetsAt: "1d" },
        { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 99, resetsAt: "1d" },
      ],
    },
  }];
  const usage = frozenUsage017();
  const rootFiber = catalogFixtureTree(env, tid, catalogProviders017(), usage);
  const ctx = catalogHarness({ env, tid, rootFiber, externalQuotaProviders: staleManualAgy });

  const live = ctx.readLive();
  assert.equal(live.usage.providerInstanceId, "codex");
  assert.equal(live.usage.providers.length, 2);
  assert.equal(live.usage.providers.find((p) => p.instanceId === "antigravity").usageLimits.windows.length, 4);

  const merged = JSON.parse(JSON.stringify(ctx.readProviders(live.usage, env, env, staleManualAgy, Date.now())));
  assert.equal(merged.length, 2);
  const mergedAgy = merged.find((p) => p.driver === "antigravity");
  assert.ok(mergedAgy);
  assert.equal(mergedAgy.displayName, "AGY");
  assert.deepEqual(mergedAgy.usageLimits.windows.map((w) => w.usedPercent).sort((a, b) => a - b), [5, 19, 49, 53]);

  const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "codex", tokens: {}, cache: {} })));
  assert.equal(out.providerQuotas.length, 3, "Codex + AGY Gemini + AGY Claude rings");
  const codex = out.providerQuotas.find((p) => p.instanceId === "codex");
  const agyGem = out.providerQuotas.find((p) => p.instanceId === "antigravity:gemini");
  const agyClaude = out.providerQuotas.find((p) => p.instanceId === "antigravity:claude");
  assert.ok(codex && agyGem && agyClaude);
  assert.equal(codex.weekly.remainingPct, 79);
  assert.equal(agyGem.weekly.remainingPct, 95);
  assert.equal(agyGem.fiveHour.remainingPct, 81);
  assert.equal(agyClaude.weekly.remainingPct, 47);
  assert.equal(agyClaude.fiveHour.remainingPct, 51);
  assert.equal(agyClaude.logoKey, "antigravity-claude");
  assert.equal(agyGem.manualProbeEligible, false);
  assert.equal(agyClaude.manualProbeEligible, false);
  assert.equal(out.providerQuotas.some((p) => p.instanceId === "antigravity:manual"), false);
  assert.equal(JSON.stringify(out).includes("AGY Stale Manual"), false);
});

test("empty-window T3 0.1.17 catalog neither overrides usage nor drops a 30-minute native quota snapshot", () => {
  const env = "remote:west";
  const tid = "empty-catalog-thread";
  const providers = catalogProviders017().map((provider) => ({
    ...provider,
    usageLimits: { ...provider.usageLimits, windows: [] },
  }));
  const usage = frozenUsage017();
  const rootFiber = catalogFixtureTree(env, tid, providers, usage);
  const ctx = catalogHarness({ env, tid, rootFiber });

  const live = ctx.readLive();
  assert.equal(live.usage, usage, "empty-window catalog must not shallow-copy/override usage");
  assert.equal("providers" in live.usage, false);

  const nativeUsage = {
    sources: [],
    providers: [{
      instanceId: "codex",
      driver: "codex",
      displayName: "Codex",
      usageLimits: {
        checkedAt: "2026-12-19T00:00:00.000Z",
        windows: [{ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 21, resetsAt: "3d" }],
      },
    }],
  };
  const t0 = Date.now();
  const seeded = JSON.parse(JSON.stringify(ctx.readProviders(nativeUsage, env, env, [], t0)));
  assert.equal(seeded.length, 1);
  assert.equal(seeded[0].instanceId, "codex");

  const withinTtl = JSON.parse(JSON.stringify(ctx.readProviders(live.usage, env, env, [], t0 + 10 * 60_000)));
  assert.equal(withinTtl.length, 1, "30-minute native snapshot survives empty-window catalog");
  assert.equal(withinTtl[0].instanceId, "codex");
  assert.equal(withinTtl[0].usageLimits.windows[0].usedPercent, 21);

  const afterTtl = JSON.parse(JSON.stringify(ctx.readProviders(live.usage, env, env, [], t0 + 31 * 60_000)));
  assert.deepEqual(afterTtl, [], "snapshot expires after 30 minutes");
});

function createPaceQuotaHarness() {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => (typeof v === "string" && Number.isFinite(Date.parse(v)) ? "iso" : v || ""),
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ")}\n` +
    `this.compute = computeQuotaAndContext; this.markup = hudQuotaRingMarkup; this.card = renderQuotaRingCardHtml; this.rows = renderQuotaRowsHtml;`,
    ctx
  );
  return {
    computeWindow(win, driver = "codex", providerInstanceId = driver) {
      ctx.live = {
        selectedProvider: providerInstanceId,
        selectedModel: "gpt-5-codex",
        usage: { providers: [{ instanceId: providerInstanceId, driver, usageLimits: { windows: [win] } }] },
      };
      const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: providerInstanceId, tokens: {}, cache: {} })));
      assert.equal(out.currentWindows.length, 1, `expected single computed window for ${providerInstanceId}`);
      return out.currentWindows[0];
    },
    computeOne(win, driver = "codex", providerInstanceId = driver) {
      ctx.live = {
        selectedProvider: providerInstanceId,
        selectedModel: "gpt-5-codex",
        usage: { providers: [{ instanceId: providerInstanceId, driver, usageLimits: { windows: [win] } }] },
      };
      const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: providerInstanceId, tokens: {}, cache: {} })));
      assert.equal(out.providerQuotas.length, 1, `expected single ring for ${providerInstanceId}`);
      return out.providerQuotas[0];
    },
    markup: (p) => ctx.markup(p),
    card: (p) => ctx.card(p),
    rows: (items) => ctx.rows(items),
  };
}

test("pace ratio 4-tier: weekly 1d/7d time left classifies 30/15/10/5% remaining into plenty/ok/mid/err across SVG and card", () => {
  const h = createPaceQuotaHarness();
  const now = Date.now();
  const resetsAt = new Date(now + 1 * 86_400_000).toISOString();
  const cases = [
    { rem: 30, tone: "plenty", hex: "#00c896" },
    { rem: 15, tone: "ok", hex: "#16a34a" },
    { rem: 10, tone: "mid", hex: "#d97706" },
    { rem: 5, tone: "err", hex: "#dc2626" },
  ];
  for (const c of cases) {
    const p = h.computeOne({ id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 100 - c.rem, resetsAt });
    assert.equal(p.weekly.remainingPct, c.rem);
    assert.equal(p.weekly.tone, c.tone, `weekly ${c.rem}% remaining with 1/7d time left -> ${c.tone}`);
    assert.equal(p.weekly.remainingTimePct, 14);
    assert.ok(p.weekly.resetsAtMs >= now + 86_399_000, "resetsAtMs resolves absolute timestamp");

    const ringHtml = h.markup(p);
    const weekArc = circleTagWithClass(ringHtml, "quota-week-arc");
    assert.match(weekArc, new RegExp(`stroke="${c.hex}"`), `topbar SVG arc stroke uses ${c.hex}`);

    const cardHtml = h.card(p);
    assert.match(cardHtml, new RegExp(`t3-qcard-pct ${c.tone}`), `card pct uses ${c.tone} class`);
    assert.match(cardHtml, new RegExp(`t3-qcard-fill ${c.tone}`), `card bar fill uses ${c.tone} class`);
    assert.match(cardHtml, /class="t3-qcard-pace-tick" style="left:14%"/);

    const rowHtml = h.rows([p.weekly]);
    assert.ok(rowHtml.includes(`t3-quota-fill ${c.tone}`), `stats row fill uses ${c.tone}`);
    assert.ok(rowHtml.includes(`t3-quota-val ${c.tone}`), `stats row value uses ${c.tone}`);
  }
  const stylesCore = fs.readFileSync(path.join(__dirname, "../hud-ui/src/renderer/styles-core.ts"), "utf8");
  assert.match(stylesCore, /\.t3-qcard-pct\.plenty\s*\{[^}]*#00c896/);
  assert.match(stylesCore, /\.t3-qcard-fill\.plenty\s*\{[^}]*#00c896/);
  assert.match(stylesCore, /\.t3-quota-fill\.plenty[^{]*\{[^}]*#00c896/);
  assert.match(stylesCore, /\.t3-quota-val\.plenty[^{]*\{[^}]*#00c896/);
  assert.match(stylesCore, /\.t3-qcard-pct\.ok\s*\{[^}]*#16a34a/);
  assert.match(stylesCore, /\.t3-qcard-fill\.ok\s*\{[^}]*#16a34a/);
  assert.match(stylesCore, /\.t3-quota-fill\.ok[^{]*\{[^}]*#16a34a/);
  assert.match(stylesCore, /\.t3-quota-val\.ok[^{]*\{[^}]*#16a34a/);
  assert.doesNotMatch(stylesCore, /#2563eb|rgb\(37,\s*99,\s*235\)|#10a37f/i, "quota styles drop blue and legacy teal");
  const stylesGit = fs.readFileSync(path.join(__dirname, "../hud-ui/src/renderer/styles-git.ts"), "utf8");
  assert.match(stylesGit, /\.t3-quota-fill\.plenty[^{]*\{[^}]*#00c896/);
  assert.match(stylesGit, /\.t3-quota-val\.plenty[^{]*\{[^}]*#00c896/);
  assert.doesNotMatch(stylesGit, /\.t3-quota-(?:fill|val)[^{]*\{[^}]*(?:#2563eb|#10a37f)/i);
  assert.match(stylesCore, /\.t3-qcard-pace-tick\s*\{[^}]*position:\s*absolute/);
});

test("pace ratio screenshot case: Antigravity Gemini 37% remaining with 2.4d/7d time left is ok (green) with 34% time tick", () => {
  const h = createPaceQuotaHarness();
  const resetsAt = new Date(Date.now() + 2.4 * 86_400_000).toISOString();
  const p = h.computeOne({ id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 63, resetsAt }, "antigravity", "antigravity");
  const w = p.weekly.remainingPct === 37 ? p.weekly : null;
  assert.ok(w, "Gemini weekly pool exposed");
  assert.equal(w.tone, "ok");
  assert.equal(w.remainingTimePct, 34);
  assert.match(circleTagWithClass(h.markup(p), "quota-week-arc"), /stroke="#16a34a"/);
  assert.match(h.card(p), /t3-qcard-fill ok/);
});

test("pace ratio monthly baseline: 43200min window (and default monthly fallback) 3d time left -> 20/10/6/3% map to plenty/ok/mid/err", () => {
  const h = createPaceQuotaHarness();
  const resetsAt = new Date(Date.now() + 3 * 86_400_000).toISOString();
  const cases = [
    { rem: 20, tone: "plenty" },
    { rem: 10, tone: "ok" },
    { rem: 6, tone: "mid" },
    { rem: 3, tone: "err" },
  ];
  for (const explicit of [43200, undefined]) {
    for (const c of cases) {
      const p = h.computeOne({ id: "mo", kind: "monthly", label: "Monthly", ...(explicit ? { windowDurationMins: explicit } : {}), usedPercent: 100 - c.rem, resetsAt });
      assert.equal(p.monthly.remainingPct, c.rem);
      assert.equal(p.monthly.tone, c.tone, `monthly (${explicit || "default"}) ${c.rem}% remaining -> ${c.tone}`);
      assert.equal(p.monthly.remainingTimePct, 10);
    }
  }
});

test("pace ratio preserves Muse reported windowDurationMins (180m not hardcoded 300m) and supports numeric epoch seconds/ms", () => {
  const h = createPaceQuotaHarness();
  const now = Date.now();
  const resetsAt = new Date(now + 36 * 60_000).toISOString();
  // 36m / 180m = 20% time (vs 12% if 300m was wrongly assumed); 25% remaining -> ratio 1.25 -> ok
  const w1 = h.computeWindow({ id: "session", kind: "session", label: "Session", windowDurationMins: 180, usedPercent: 75, resetsAt }, "muse", "muse");
  assert.equal(w1.windowDurationMins, 180);
  assert.equal(w1.remainingTimePct, 20, "Muse session uses reported 180m denominator");
  assert.equal(w1.tone, "ok");
  const card1 = h.card({ instanceId: "muse", driver: "muse", name: "Muse", weekly: null, fiveHour: w1 });
  assert.match(card1, /t3-qcard-fill ok/);
  assert.match(card1, /t3-qcard-lbl">3 小时</, "Muse card labels reported 180m duration");
  assert.match(card1, /class="t3-qcard-pace-tick" style="left:20%"/);

  const w2 = h.computeWindow({ id: "session", kind: "session", label: "Session", windowDurationMins: 180, usedPercent: 65, resetsAt }, "muse", "muse");
  assert.equal(w2.remainingPct, 35);
  assert.equal(w2.tone, "ok", "short session window caps at ok (regular green), never plenty emerald");
  assert.match(h.card({ instanceId: "muse", driver: "muse", name: "Muse", weekly: null, fiveHour: w2 }), /t3-qcard-fill ok/);
  assert.doesNotMatch(h.card({ instanceId: "muse", driver: "muse", name: "Muse", weekly: null, fiveHour: w2 }), /t3-qcard-fill plenty/);

  // Numeric epoch seconds (<1e12) and epoch ms (>=1e12) with 5h default 300m: 60m left -> 20% time
  for (const numReset of [Math.floor((now + 3_600_000) / 1000), now + 3_600_000]) {
    const pn = h.computeOne({ id: "5h", kind: "fiveHour", label: "5-hour", usedPercent: 75, resetsAt: numReset });
    assert.ok(Math.abs(pn.fiveHour.resetsAtMs - (now + 3_600_000)) <= 1000, "numeric reset parsed to ms");
    assert.equal(pn.fiveHour.remainingTimePct, 20, "default 300m session denominator applies when windowDurationMins omitted");
    assert.equal(pn.fiveHour.tone, "ok");
  }
});

test("pace ratio fallback for relative resetsAt, pace tick rendering, imminent-reset plenty and zero-remaining err invariant", () => {
  const h = createPaceQuotaHarness();
  const relativeCases = [
    { rem: 80, tone: "ok" },
    { rem: 30, tone: "mid" },
    { rem: 10, tone: "err" },
  ];
  for (const c of relativeCases) {
    const p = h.computeOne({ id: "wk", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 100 - c.rem, resetsAt: "5d" });
    assert.equal(p.weekly.tone, c.tone, "relative resetsAt falls back to legacy 3-tier tone");
    assert.equal(p.weekly.resetsAtMs, null);
    assert.equal(p.weekly.remainingTimePct, null);
    assert.equal(p.weekly.paceRatio, null);
    assert.doesNotMatch(h.card(p), /t3-qcard-pace-tick/, "relative resetsAt renders no pace tick");
  }

  // Imminent reset (rawTimePct <= 0.5%) with remaining > 0 -> plenty emerald ONLY for weekly/monthly, ok green for 5h/short windows; 0% stays err red
  const soonIso = new Date(Date.now() + 30_000).toISOString();
  const soon = h.computeOne({ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 92, resetsAt: soonIso });
  assert.equal(soon.fiveHour.tone, "ok", "5-hour window never uses plenty emerald even when reset is imminent");
  assert.equal(soon.fiveHour.remainingTimePct, 0);
  assert.match(circleTagWithClass(h.markup(soon), "quota-five-arc"), /stroke="#16a34a"/);
  assert.doesNotMatch(h.markup(soon), /#00c896/);

  const soonWeekly = h.computeOne({ id: "wk", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 92, resetsAt: soonIso });
  assert.equal(soonWeekly.weekly.tone, "plenty", "weekly window still gets plenty emerald when reset is imminent");
  assert.match(circleTagWithClass(h.markup(soonWeekly), "quota-week-arc"), /stroke="#00c896"/);

  const highFive = h.computeOne({ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 10, resetsAt: new Date(Date.now() + 30 * 60_000).toISOString() });
  assert.equal(highFive.fiveHour.tone, "ok", "5-hour window with high pace ratio (90% rem / 10% time) caps at regular green ok");
  assert.match(circleTagWithClass(h.markup(highFive), "quota-five-arc"), /stroke="#16a34a"/);
  assert.doesNotMatch(h.card(highFive), /plenty/);

  const highDaily = h.computeWindow({ id: "daily", kind: "daily", label: "Daily", windowDurationMins: 1440, usedPercent: 10, resetsAt: new Date(Date.now() + 2 * 3600_000).toISOString() }, "devin", "devin");
  assert.equal(highDaily.tone, "ok", "daily window also caps at regular green ok (only weekly/monthly get plenty)");

  const chineseCycle5h = h.computeOne({
    id: "5h",
    kind: "fiveHour",
    label: "5小时周期",
    windowDurationMins: 300,
    usedPercent: 10,
    resetsAt: new Date(Date.now() + 30 * 60_000).toISOString(),
  });
  assert.equal(chineseCycle5h.weekly, null, "5小时周期 must not be misclassified as weekly");
  assert.ok(chineseCycle5h.fiveHour, "5小时周期 stays in fiveHour slot");
  assert.equal(chineseCycle5h.fiveHour.tone, "ok", "5小时周期 caps at regular green ok, never plenty");
  assert.match(circleTagWithClass(h.markup(chineseCycle5h), "quota-five-arc"), /stroke="#16a34a"/);
  assert.doesNotMatch(h.markup(chineseCycle5h), /#00c896/);

  const zero = h.computeOne({ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 100, resetsAt: new Date(Date.now() + 60_000).toISOString() });
  assert.equal(zero.fiveHour.remainingPct, 0);
  assert.equal(zero.fiveHour.tone, "err", "0% remaining is err even when reset is imminent");
  assert.match(circleTagWithClass(h.markup(zero), "quota-five-arc"), /stroke="#dc2626"/);
  assert.match(h.card(zero), /t3-qcard-pct err/);
  assert.match(h.card(zero), /class="t3-qcard-pace-tick" style="left:0%"/);
});

function createCatalogPipelineHarness() {
  const ctx = vm.createContext({
    readLiveT3State: () => ctx.live,
    providerCatalogCache: new WeakMap(),
    toEpochMs: (v) => (typeof v === "number" && Number.isFinite(v) ? v : typeof v === "string" && Number.isFinite(Date.parse(v)) ? Date.parse(v) : null),
    formatResetShort: (v) => (typeof v === "string" && Number.isFinite(Date.parse(v)) ? "iso" : v || ""),
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
    quotaRings: { children: [], contains: () => false, innerHTML: "" },
    document: { activeElement: null },
  });
  vm.runInContext(
    `${source.match(/  function sanitizeProviderCatalog\([^]*?\n  \}/)?.[0] || (() => { throw new Error("sanitizeProviderCatalog missing"); })()}\n` +
    `${sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(")}\n` +
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  // src/renderer/stats-render.ts")}\n` +
    `this.sanitize = sanitizeProviderCatalog; this.compute = computeQuotaAndContext; this.markup = hudQuotaRingMarkup; this.card = renderQuotaRingCardHtml; this.renderRings = renderQuotaRing;`,
    ctx
  );
  return {
    ctx,
    computeSanitized(rawProviders, selectedProvider = "codex", selectedModel = "gpt-5-codex") {
      const sanitized = JSON.parse(JSON.stringify(ctx.sanitize(rawProviders)));
      ctx.live = { selectedProvider, selectedModel, usage: { providers: sanitized } };
      const out = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: selectedProvider, tokens: {}, cache: {} })));
      return { sanitized, out };
    },
    markup: (p) => ctx.markup(p),
    card: (p) => ctx.card(p),
  };
}

test("R1 P1 pipeline: Unix epoch-seconds resetsAt flows through real sanitizeProviderCatalog -> computeQuotaAndContext without 1970 plenty misclassification", () => {
  const h = createCatalogPipelineHarness();
  const now = Date.now();
  const epochSec = Math.floor((now + 3_600_000) / 1000); // 1 hour in the future, seconds unit
  const { sanitized, out } = h.computeSanitized([
    {
      instanceId: "codex",
      driver: "codex",
      usageLimits: {
        windows: [{ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 75, resetsAt: epochSec }],
      },
    },
  ]);
  const normReset = sanitized[0].usageLimits.windows[0].resetsAt;
  assert.equal(typeof normReset, "string", "sanitizeProviderCatalog normalizes numeric resetsAt to ISO string");
  const normMs = Date.parse(normReset);
  assert.ok(Number.isFinite(normMs) && normMs > now + 3_590_000, `epoch seconds converted to ms (not 1970): got ${normReset}`);
  assert.equal(out.providerQuotas.length, 1);
  const five = out.providerQuotas[0].fiveHour;
  assert.ok(five, "300m window maps to fiveHour ring");
  assert.equal(five.remainingPct, 25);
  assert.equal(five.remainingTimePct, 20, "1h remaining / 300m window = 20% time left");
  assert.equal(five.tone, "ok", "25% quota vs 20% time is ratio 1.25 -> ok (green), never plenty from 1970");
  assert.match(circleTagWithClass(h.markup(out.providerQuotas[0]), "quota-five-arc"), /stroke="#16a34a"/);
  assert.doesNotMatch(h.markup(out.providerQuotas[0]), /#00c896|#2563eb/);
  assert.match(h.card(out.providerQuotas[0]), /t3-qcard-fill ok/);
  assert.doesNotMatch(h.card(out.providerQuotas[0]), /t3-qcard-pace-tick"[^>]*left:0%/);
});

test("R1 P2 stale resetsAt (>60s past) falls back to static 3-tier tone with null remainingTimePct and no pace tick", () => {
  const h = createCatalogPipelineHarness();
  const now = Date.now();
  const staleCases = [
    { resetsAt: new Date(now - 10 * 60_000).toISOString(), label: "10m-old ISO" },
    { resetsAt: Math.floor((now - 10 * 60_000) / 1000), label: "10m-old epoch seconds" },
    { resetsAt: "1970-01-21T12:00:00.000Z", label: "1970 ISO" },
  ];
  for (const c of staleCases) {
    const { out } = h.computeSanitized([
      {
        instanceId: "codex",
        driver: "codex",
        usageLimits: {
          windows: [{ id: "wk", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 70, resetsAt: c.resetsAt }],
        },
      },
    ]);
    const wk = out.providerQuotas[0].weekly;
    assert.equal(wk.remainingPct, 30, c.label);
    assert.equal(wk.tone, "mid", `${c.label}: stale reset must use static 3-tier mid, not plenty`);
    assert.equal(wk.remainingTimePct, null, `${c.label}: stale reset has null remainingTimePct`);
    assert.equal(wk.paceRatio, null, `${c.label}: stale reset has null paceRatio`);
    assert.doesNotMatch(circleTagWithClass(h.markup(out.providerQuotas[0]), "quota-week-arc"), /#00c896|#2563eb/);
    assert.match(circleTagWithClass(h.markup(out.providerQuotas[0]), "quota-week-arc"), /stroke="#d97706"/);
    assert.doesNotMatch(h.card(out.providerQuotas[0]), /t3-qcard-pace-tick/);
  }

  // 0% remaining stays err even for stale reset
  const { out: zeroOut } = h.computeSanitized([
    {
      instanceId: "codex",
      driver: "codex",
      usageLimits: {
        windows: [{ id: "wk", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 100, resetsAt: new Date(now - 5 * 60_000).toISOString() }],
      },
    },
  ]);
  assert.equal(zeroOut.providerQuotas[0].weekly.tone, "err");
});

test("renderQuotaRing signature ignores unrendered paceRatio changes but updates on tone/remainingTimePct changes", () => {
  const buttons = [0, 1].map(() => ({
    attrs: new Map(),
    setAttribute(k, v) { this.attrs.set(k, String(v)); },
    getAttribute(k) { return this.attrs.has(k) ? this.attrs.get(k) : null; },
    removeAttribute(k) { this.attrs.delete(k); },
    toggleAttribute(k, on) { if (on) this.attrs.set(k, ""); else this.attrs.delete(k); },
    focus() {},
  }));
  const quotaRingsMock = {
    children: buttons,
    contains: () => false,
    _html: "",
    writes: 0,
    get innerHTML() { return this._html; },
    set innerHTML(v) { this._html = v; this.writes += 1; },
  };
  const ctx = vm.createContext({
    document: { activeElement: null },
    quotaRings: quotaRingsMock,
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  // src/renderer/stats-render.ts")}\n` +
    `this.render = renderQuotaRing;`,
    ctx
  );
  const makeProviders = (paceRatio, tone = "plenty", remainingTimePct = 1) => [{
    instanceId: "codex", driver: "codex", logoKey: "codex", name: "Codex",
    weekly: { kind: "weekly", label: "Weekly", windowDurationMins: 10080, remainingPct: 30, tone, remainingTimePct, paceRatio, resetsAtMs: 9999999999999, reset: "2h", burnShort: "~3h", justReset: false },
    fiveHour: null,
  }];
  ctx.render(makeProviders(1.25));
  assert.equal(quotaRingsMock.writes, 1);
  ctx.render(makeProviders(1.18));
  ctx.render(makeProviders(1.09));
  assert.equal(quotaRingsMock.writes, 1, "paceRatio-only changes must not rebuild header rings DOM");
  ctx.render(makeProviders(1.09, "ok", 1));
  assert.equal(quotaRingsMock.writes, 2, "tone change still rebuilds header rings DOM");
  ctx.render(makeProviders(1.09, "ok", 5));
  assert.equal(quotaRingsMock.writes, 3, "remainingTimePct change still rebuilds header rings DOM (cache tick tooltip freshness)");
});

function createOuterExhaustedHarness() {
  const ctx = vm.createContext({
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
  });
  vm.runInContext(
    `${sliceBetween("  function renderQuotaRingCardHtml(", "  function renderQuotaRingPopover(")}\n` +
    `${sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ")}\n` +
    `this.markup = hudQuotaRingMarkup; this.card = renderQuotaRingCardHtml;`,
    ctx
  );
  return {
    markup: (p) => ctx.markup(p),
    card: (p) => ctx.card(p),
    setLang: (l) => { ctx.hudLang = l; },
  };
}

test("outer-window-exhausted: weekly 0% hides inner 5-hour ring, tooltip and card while clearing 12-o'clock dot (zh & en)", () => {
  const h = createOuterExhaustedHarness();
  const provider = {
    instanceId: "codex",
    driver: "codex",
    name: "Codex",
    monthly: null,
    weekly: { kind: "weekly", label: "Weekly", remainingPct: 0, tone: "err", reset: "3d" },
    fiveHour: { kind: "fiveHour", label: "5-hour", remainingPct: 100, tone: "ok", reset: "2h" },
  };
  for (const lang of ["zh", "en"]) {
    h.setLang(lang);
    const ring = h.markup(provider);
    const weekArc = circleTagWithClass(ring, "quota-week-arc");
    assert.ok(weekArc, "weekly outer arc still rendered");
    assert.match(weekArc, /stroke-opacity="0"/, "0% outer arc has no residual stroke dot");
    assert.match(weekArc, /stroke="#dc2626"/, "arc stroke attribute kept for contract compatibility");
    assert.equal(circleTagWithClass(ring, "quota-five-arc"), "", "no inner five-hour arc when weekly is exhausted");
    assert.doesNotMatch(ring, /5 小时|5-hour/, `tooltip omits 5-hour (${lang})`);

    const card = h.card(provider);
    assert.match(card, /额度|Quota/, `badge reflects remaining visible outer window (${lang})`);
    assert.doesNotMatch(card, /双环额度|三环额度|Dual Ring|Triple Ring/);
    assert.match(card, /周额度（外圈）|Weekly \(outer\)/);
    assert.match(card, /0%/);
    assert.doesNotMatch(card, /5 小时|5-hour/, `card omits 5-hour window (${lang})`);
    assert.equal((card.match(/class="t3-qcard-win"/g) || []).length, 1, "only one card section rendered");
    assert.equal((card.match(/class="t3-qcard-fill/g) || []).length, 1, "only one progress bar rendered");
  }
});

test("outer-window-exhausted: monthly 0% hides weekly and 5-hour everywhere while keeping monthly outer ring", () => {
  const h = createOuterExhaustedHarness();
  const provider = {
    instanceId: "opencode-go",
    driver: "opencode",
    name: "OpenCode Go",
    monthly: { kind: "monthly", label: "Monthly", remainingPct: 0, tone: "err", reset: "12d" },
    weekly: { kind: "weekly", label: "Weekly", remainingPct: 50, tone: "ok", reset: "3d" },
    fiveHour: { kind: "fiveHour", label: "5-hour", remainingPct: 80, tone: "ok", reset: "2h" },
  };
  for (const lang of ["zh", "en"]) {
    h.setLang(lang);
    const ring = h.markup(provider);
    assert.match(circleTagWithClass(ring, "quota-month-arc"), /stroke-opacity="0"/);
    assert.equal(circleTagWithClass(ring, "quota-week-arc"), "", "weekly arc hidden when monthly exhausted");
    assert.equal(circleTagWithClass(ring, "quota-five-arc"), "", "five-hour arc hidden when monthly exhausted");
    assert.doesNotMatch(ring, /周额度|Weekly|5 小时|5-hour|is-triple/);

    const card = h.card(provider);
    assert.match(card, /月额度（外圈）|Monthly \(outer\)/);
    assert.match(card, />0%</);
    assert.doesNotMatch(card, /周额度|Weekly|5 小时|5-hour|三环额度|Triple Ring|双环额度|Dual Ring/);
    assert.equal((card.match(/class="t3-qcard-win"/g) || []).length, 1);
  }
});

test("outer-window-exhausted: non-exhausted outer weekly 37% (ok green) stays green and keeps inner five-hour ring", () => {
  const h = createOuterExhaustedHarness();
  const provider = {
    instanceId: "antigravity:gemini",
    driver: "antigravity",
    name: "Antigravity · Gemini",
    monthly: null,
    weekly: { kind: "weekly", label: "Gemini · Weekly", remainingPct: 37, tone: "ok", remainingTimePct: 34, reset: "2.4d" },
    fiveHour: { kind: "fiveHour", label: "Gemini · 5-hour", remainingPct: 82, tone: "ok", reset: "2h" },
  };
  const ring = h.markup(provider);
  assert.match(circleTagWithClass(ring, "quota-week-arc"), /stroke="#16a34a"/);
  assert.doesNotMatch(circleTagWithClass(ring, "quota-week-arc"), /stroke-opacity="0"/);
  assert.ok(circleTagWithClass(ring, "quota-five-arc"), "inner five-hour arc rendered when weekly > 0%");
  assert.match(ring, /5 小时/);

  const card = h.card(provider);
  assert.match(card, /Gemini 独立池/);
  assert.match(card, /37%/);
  assert.match(card, /5 小时（内圈）/);
  assert.match(card, /82%/);
  assert.equal((card.match(/class="t3-qcard-win"/g) || []).length, 2);
});

test("outer-window-exhausted rounding parity: weekly 0.4% + fiveHour 100% rounds to 0% across card, tooltip and SVG arc", () => {
  const h = createOuterExhaustedHarness();
  const provider = {
    instanceId: "codex",
    driver: "codex",
    name: "Codex",
    monthly: null,
    weekly: { kind: "weekly", label: "Weekly", remainingPct: 0.4, tone: "err", reset: "3d" },
    fiveHour: { kind: "fiveHour", label: "5-hour", remainingPct: 100, tone: "ok", reset: "2h" },
  };
  const ring = h.markup(provider);
  assert.match(ring, /周额度（外圈）: 0% 剩余/);
  assert.doesNotMatch(ring, /0\.4%/, "tooltip must not show unrounded 0.4%");
  const weekArc = circleTagWithClass(ring, "quota-week-arc");
  assert.match(weekArc, /stroke-opacity="0"/);
  assert.match(weekArc, /stroke-dashoffset="84\.82"/, "0.4% rounded to 0 -> full dashoffset (empty arc)");
  assert.equal(circleTagWithClass(ring, "quota-five-arc"), "", "five-hour arc hidden when rounded weekly is 0%");

  const card = h.card(provider);
  assert.match(card, /周额度（外圈）/);
  assert.match(card, />0%</);
  assert.doesNotMatch(card, /0\.4%|5 小时/);
});

test("quota card badge counts visible rings: monthly 60% + fiveHour 80% (no weekly) shows Dual Ring", () => {
  const h = createOuterExhaustedHarness();
  const provider = {
    instanceId: "opencode-go",
    driver: "opencode",
    name: "OpenCode Go",
    monthly: { kind: "monthly", label: "Monthly", remainingPct: 60, tone: "ok", reset: "12d" },
    weekly: null,
    fiveHour: { kind: "fiveHour", label: "5-hour", remainingPct: 80, tone: "ok", reset: "2h" },
  };
  h.setLang("zh");
  const zhCard = h.card(provider);
  assert.match(zhCard, /双环额度/);
  assert.match(zhCard, /60%/);
  assert.match(zhCard, /80%/);
  h.setLang("en");
  assert.match(h.card(provider), /Dual Ring/);
});

// ---------- External muse-cli freshness merge over native Fiber Muse ----------

const museMergeToEpochMs = (v) => {
  if (v == null) return null;
  if (typeof v === "number") return Number.isFinite(v) ? v : null;
  const n = Number(v);
  if (Number.isFinite(n) && String(v).trim() !== "" && /^\d+(\.\d+)?$/.test(String(v).trim())) return n < 1e12 && n > 1e6 ? n * 1000 : n;
  const t = Date.parse(String(v));
  return Number.isFinite(t) ? t : null;
};

function createMuseMergeHarness(extra = {}) {
  const ctx = vm.createContext({
    toEpochMs: museMergeToEpochMs,
    formatResetShort: (v) => (v == null ? "" : String(v)),
    hudLang: "en",
    hudLocalQuotaEnvironmentId: "local-env",
    externalQuotaProviders: [],
    agyManualState: { canProbe: true },
    getValidRemoteExternalQuotas: () => [],
    escapeHtml: (v) => String(v),
    formatCompactTokens: (v) => String(v),
    formatWanTokens: (v) => String(v),
    ...extra,
  });
  vm.runInContext(
    sliceBetween("  function toEpochMs(", "  // src/renderer/backend-rpc.ts") + "\n" +
      sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(") + "\n" +
      "this.merge = mergeUsageLimitProviders; this.readProviders = readHudQuotaProviders;",
    ctx,
  );
  return ctx;
}

function museProvider({ instanceId = "muse", checkedAt, windows }) {
  return {
    instanceId,
    providerInstanceId: instanceId,
    driver: "muse",
    displayName: "Muse",
    ...(checkedAt != null ? { checkedAt } : {}),
    usageLimits: { ...(checkedAt != null ? { checkedAt } : {}), windows },
  };
}

test("external muse-cli merge 1: fresher external muse overwrites stale native Muse without duplicate windows", () => {
  const c = createMuseMergeHarness();
  const now = Date.now();
  const native = museProvider({
    instanceId: "muse-native",
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 40, resetsAt: new Date(now + 5 * 86_400_000).toISOString() },
      { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 80, resetsAt: new Date(now + 3600_000).toISOString() },
    ],
  });
  const ext = museProvider({
    instanceId: "muse-cli",
    checkedAt: now - 10_000,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 25, resetsAt: new Date(now + 5 * 86_400_000).toISOString() },
      { id: "5h", kind: "session", label: "Session", windowDurationMins: 300, usedPercent: 12, checkedAt: now - 5_000, resetsAt: new Date(now + 4 * 3600_000).toISOString() },
    ],
  });
  const out = JSON.parse(JSON.stringify(c.merge([native], [], [ext], now)));
  assert.equal(out.length, 1);
  assert.equal(out[0].instanceId, "muse-native", "keeps native instanceId/driver identity");
  assert.equal(out[0].driver, "muse");
  assert.equal(out[0].usageLimits.windows.length, 2, "exactly 1 weekly + 1 session window");
  const wk = out[0].usageLimits.windows.find((w) => w.kind === "weekly");
  const ses = out[0].usageLimits.windows.filter((w) => w.kind !== "weekly");
  assert.equal(wk.usedPercent, 25);
  assert.equal(ses.length, 1);
  assert.equal(ses[0].usedPercent, 12);
  assert.equal(100 - ses[0].usedPercent, 88);
});

test("external muse-cli merge 2: newer native Muse never regresses, but expired native reset (>60s) is replaced by fresh external", () => {
  const c = createMuseMergeHarness();
  const now = Date.now();
  const native = museProvider({
    checkedAt: now - 5_000,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 33, checkedAt: now - 5_000, resetsAt: new Date(now + 3 * 86_400_000).toISOString() },
      { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 44, checkedAt: now - 5_000, resetsAt: new Date(now + 3600_000).toISOString() },
    ],
  });
  const olderExt = museProvider({
    instanceId: "muse-cli",
    checkedAt: now - 60_000,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 10, resetsAt: new Date(now + 3 * 86_400_000).toISOString() },
      { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 5, resetsAt: new Date(now + 3600_000).toISOString() },
    ],
  });
  const out1 = JSON.parse(JSON.stringify(c.merge([native], [], [olderExt], now)));
  assert.equal(out1[0].usageLimits.windows.find((w) => w.kind === "weekly").usedPercent, 33);
  assert.equal(out1[0].usageLimits.windows.find((w) => w.kind !== "weekly").usedPercent, 44);

  const expiredNative = museProvider({
    checkedAt: now - 5_000,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 33, resetsAt: new Date(now + 3 * 86_400_000).toISOString() },
      { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 99, checkedAt: now, resetsAt: new Date(now - 120_000).toISOString() },
    ],
  });
  const freshWindowExt = museProvider({
    instanceId: "muse-cli",
    checkedAt: now - 10_000,
    windows: [
      { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 7, resetsAt: new Date(now + 2 * 3600_000).toISOString() },
    ],
  });
  const out2 = JSON.parse(JSON.stringify(c.merge([expiredNative], [], [freshWindowExt], now)));
  const sessions = out2[0].usageLimits.windows.filter((w) => w.kind !== "weekly");
  assert.equal(sessions.length, 1);
  assert.equal(sessions[0].usedPercent, 7, "expired native session window (>60s past reset) replaced by fresh external");
});

test("external muse-cli merge 3 (red line): native windowDurationMins 180 is strictly preserved over external 300 without duplicating session", () => {
  const c = createMuseMergeHarness();
  const now = Date.now();
  const nextReset = new Date(now + 2 * 3600_000).toISOString();
  const native = museProvider({
    checkedAt: now - 300_000,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 30, resetsAt: new Date(now + 5 * 86_400_000).toISOString() },
      { id: "session", kind: "session", label: "Session", windowDurationMins: 180, usedPercent: 75, resetsAt: new Date(now - 1000).toISOString() },
    ],
  });
  const ext = museProvider({
    instanceId: "muse-cli",
    checkedAt: now,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 20, resetsAt: new Date(now + 5 * 86_400_000).toISOString() },
      { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 15, resetsAt: nextReset },
    ],
  });
  const out = JSON.parse(JSON.stringify(c.merge([native], [], [ext], now)));
  assert.equal(out.length, 1);
  assert.equal(out[0].usageLimits.windows.length, 2, "only 1 weekly + 1 session window");
  const sessions = out[0].usageLimits.windows.filter((w) => w.kind !== "weekly" && w.id !== "weekly");
  assert.equal(sessions.length, 1);
  assert.equal(sessions[0].usedPercent, 15, "usedPercent comes from fresher external");
  assert.equal(sessions[0].resetsAt, nextReset, "resetsAt comes from fresher external");
  assert.equal(sessions[0].windowDurationMins, 180, "native windowDurationMins 180 strictly preserved, never rewritten to 300");
});

test("external muse-cli merge 4: external-only muse-cli (300m + weekly) produces full Muse dual rings", () => {
  const c = createMuseMergeHarness();
  const now = Date.now();
  const ext = museProvider({
    instanceId: "muse-cli",
    checkedAt: now,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 18, resetsAt: new Date(now + 4 * 86_400_000).toISOString() },
      { id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 22, resetsAt: new Date(now + 2 * 3600_000).toISOString() },
    ],
  });
  const out = JSON.parse(JSON.stringify(c.merge([], [], [ext], now)));
  assert.equal(out.length, 1);
  assert.equal(out[0].usageLimits.windows.length, 2);
  assert.ok(out[0].usageLimits.windows.some((w) => w.kind === "weekly" && w.usedPercent === 18));
  assert.ok(out[0].usageLimits.windows.some((w) => w.kind !== "weekly" && w.windowDurationMins === 300 && w.usedPercent === 22));

  // Real computeQuotaAndContext -> providerQuotas -> hudQuotaRingMarkup dual-ring rendering (local environment, no native Muse)
  const ctx = vm.createContext({
    readLiveT3State: () => ({
      environmentId: "local-env",
      selectedProvider: "muse-cli",
      selectedModel: "muse-ember",
      usage: { providers: [], sources: [] },
    }),
    toEpochMs: museMergeToEpochMs,
    formatResetShort: (v) => (v ? "2h" : ""),
    escapeHtml: (v) => String(v).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll('"', "&quot;"),
    hudLang: "zh",
    hudLocalQuotaEnvironmentId: "local-env",
    externalQuotaProviders: [ext],
    agyManualState: { canProbe: true },
    getValidRemoteExternalQuotas: () => [],
    formatCompactTokens: (v) => String(v),
    formatWanTokens: (v) => String(v),
  });
  vm.runInContext(
    sliceBetween("  function toEpochMs(", "  // src/renderer/backend-rpc.ts") + "\n" +
      sliceBetween("  const quotaBurnSamples = new Map();", "  function formatContextPair(") + "\n" +
      sliceBetween("  const HUD_PROVIDER_LOGOS = ", "  let lastQuotaRingsSig = ") + "\n" +
      "this.compute = computeQuotaAndContext; this.markup = hudQuotaRingMarkup;",
    ctx,
  );
  const computed = JSON.parse(JSON.stringify(ctx.compute({ ok: true, provider: "muse-cli", tokens: {}, cache: {} })));
  const museRing = computed.providerQuotas.find((p) => p.driver === "muse");
  assert.ok(museRing, "providerQuotas contains Muse ring from external-only muse-cli");
  assert.ok(museRing.weekly && museRing.fiveHour, "both weekly and fiveHour rings are non-null");
  assert.equal(museRing.weekly.remainingPct, 82);
  assert.equal(museRing.fiveHour.remainingPct, 78);
  const ringSvg = ctx.markup(museRing);
  assert.ok(circleTagWithClass(ringSvg, "quota-week-arc"), "hudQuotaRingMarkup renders outer weekly arc");
  assert.ok(circleTagWithClass(ringSvg, "quota-five-arc"), "hudQuotaRingMarkup renders inner five-hour arc");
});


test("external muse-cli merge 5: non-Muse external providers still skipped with native buckets, and remote env never mixes local Muse", () => {
  const c = createMuseMergeHarness({ hudLocalQuotaEnvironmentId: "local-env" });
  const now = Date.now();
  const nativeCodex = {
    instanceId: "codex",
    driver: "codex",
    displayName: "Codex",
    usageLimits: { windows: [{ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 41 }] },
  };
  const extDevin = { instanceId: "devin-ext", driver: "devin", displayName: "Devin", usageLimits: { windows: [{ id: "daily", kind: "daily", label: "Daily", usedPercent: 99 }] } };
  const extCodex = { instanceId: "codex", driver: "codex", displayName: "Codex Ext", usageLimits: { windows: [{ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 99 }] } };
  const nativeDevinSameId = {
    instanceId: "devin-team",
    driver: "devin",
    displayName: "Devin Native",
    usageLimits: { windows: [{ id: "daily", kind: "daily", label: "Daily", usedPercent: 12 }] },
  };
  const devinBySameId = { instanceId: "devin-cloud", driver: "devin", displayName: "Devin Cloud", usageLimits: { windows: [{ id: "daily", kind: "daily", label: "Daily", usedPercent: 88 }] } };
  const outNonMuse = JSON.parse(JSON.stringify(c.merge([nativeCodex, nativeDevinSameId], [], [extDevin, extCodex, devinBySameId], now)));
  assert.equal(outNonMuse.length, 2, "Devin external skipped by fuzzy devin id match; codex external skipped by exact id match");
  assert.equal(outNonMuse.find((p) => p.instanceId === "codex").usageLimits.windows[0].usedPercent, 41);
  assert.equal(outNonMuse.find((p) => p.instanceId === "devin-team").usageLimits.windows[0].usedPercent, 12);

  // AGY / OpenCode external providers skipped when same-key native bucket has windows
  const agyNative = { instanceId: "antigravity", driver: "antigravity", displayName: "AGY", usageLimits: { windows: [{ id: "g", kind: "weekly", label: "Gemini Weekly", usedPercent: 11 }] } };
  const agyExt = { instanceId: "antigravity", driver: "antigravity", displayName: "AGY Ext", usageLimits: { windows: [{ id: "g", kind: "weekly", label: "Gemini Weekly", usedPercent: 99 }] } };
  const ocNative = { instanceId: "opencode", driver: "opencode", displayName: "OC", usageLimits: { windows: [{ id: "m", kind: "monthly", label: "Monthly", usedPercent: 22 }] } };
  const ocExt = { instanceId: "opencode", driver: "opencode", displayName: "OC Ext", usageLimits: { windows: [{ id: "m", kind: "monthly", label: "Monthly", usedPercent: 99 }] } };
  const outAgyOc = JSON.parse(JSON.stringify(c.merge([agyNative, ocNative], [], [agyExt, ocExt], now)));
  assert.equal(outAgyOc.find((p) => p.instanceId === "antigravity").usageLimits.windows[0].usedPercent, 11);
  assert.equal(outAgyOc.find((p) => p.instanceId === "opencode").usageLimits.windows[0].usedPercent, 22);

  // Remote Connect environment must never receive local externalProviders (including external Muse)
  const localMuseExt = museProvider({
    instanceId: "muse-cli",
    checkedAt: now,
    windows: [{ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 5 }],
  });
  const remoteUsage = { providers: [museProvider({ instanceId: "muse", checkedAt: now - 60_000, windows: [{ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 66 }] })] };
  const remoteOut = JSON.parse(JSON.stringify(c.readProviders(remoteUsage, "remote-env", "local-env", [localMuseExt], now)));
  const remoteMuse = remoteOut.find((p) => String(p.driver || "").toLowerCase() === "muse");
  assert.ok(remoteMuse);
  assert.equal(remoteMuse.usageLimits.windows.length, 1);
  assert.equal(remoteMuse.usageLimits.windows[0].usedPercent, 66, "remote Muse untouched by local external muse-cli");

  // Local environment DOES pass now and merges external muse-cli over stale native Muse
  const localUsage = { providers: [museProvider({ checkedAt: now - 600_000, windows: [{ id: "5h", kind: "fiveHour", label: "5-hour", windowDurationMins: 300, usedPercent: 80, resetsAt: new Date(now - 10_000).toISOString() }] })] };
  const localOut = JSON.parse(JSON.stringify(c.readProviders(localUsage, "local-env", "local-env", [localMuseExt], now)));
  assert.equal(localOut[0].usageLimits.windows[0].usedPercent, 5, "local branch passes now into mergeUsageLimitProviders");
});

test("external muse-cli merge 6: multiple stale native session windows dedupe to one and keep native explicit duration 180", () => {
  const c = createMuseMergeHarness();
  const now = Date.now();
  const nextReset = new Date(now + 90 * 60_000).toISOString();
  const native = museProvider({
    checkedAt: now - 900_000,
    windows: [
      { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 30, checkedAt: now - 900_000, resetsAt: new Date(now + 5 * 86_400_000).toISOString() },
      { id: "daily", kind: "daily", label: "Daily", windowDurationMins: 1440, usedPercent: 40, checkedAt: now - 900_000, resetsAt: new Date(now + 12 * 3600_000).toISOString() },
      { id: "5h", kind: "fiveHour", label: "5-hour", usedPercent: 55, checkedAt: now - 300_000, resetsAt: new Date(now - 600_000).toISOString() },
      { id: "session-180", kind: "session", label: "Session 180m", windowDurationMins: 180, usedPercent: 70, checkedAt: now - 200_000, resetsAt: new Date(now - 500_000).toISOString() },
    ],
  });
  const ext = museProvider({
    instanceId: "muse-cli",
    checkedAt: now,
    windows: [
      { id: "session", kind: "session", label: "Session", windowDurationMins: 300, usedPercent: 9, checkedAt: now, resetsAt: nextReset },
    ],
  });
  const out = JSON.parse(JSON.stringify(c.merge([native], [], [ext], now)));
  assert.equal(out.length, 1);
  const isSessionOnly = (w) =>
    w.kind !== "weekly" && w.kind !== "daily" && w.windowDurationMins !== 1440 && !/weekly|周|daily|日额度/i.test(String(w.label || w.id || "")) && w.kind !== "monthly";
  const sessions = out[0].usageLimits.windows.filter(isSessionOnly);
  const daily = out[0].usageLimits.windows.find((w) => w.kind === "daily");
  assert.equal(out[0].usageLimits.windows.length, 3, "weekly + preserved daily + 1 deduped session window remain");
  assert.ok(daily && daily.usedPercent === 40, "native daily window is not deleted by session dedup");
  assert.equal(sessions.length, 1, "all stale native isSessionLike entries replaced by a single session window");
  assert.equal(sessions[0].usedPercent, 9, "usedPercent from fresher external");
  assert.equal(sessions[0].resetsAt, nextReset, "resetsAt from fresher external");
  assert.equal(sessions[0].windowDurationMins, 180, "native explicit windowDurationMins 180 preserved");
});

