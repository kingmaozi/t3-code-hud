"use strict";

/**
 * hub-model-rates.cjs — Single-source fallback model rate table (USD per token).
 *
 * Consumed by:
 * - src/backend.cjs (HUD fallback when model is absent from usage-model-rates.json,
 *   and exported as pure JSON data to renderer via getConfig())
 * - src/memory-vault.cjs (Dream cost estimation via mode: "dream")
 * - src/renderer-ui.js (consumes backend-pushed FALLBACK_MODEL_RATE_RULES)
 */

const PER_MILLION = 1e6;

function ratePer1M(input, output, cacheRead, cacheWrite) {
  return Object.freeze({
    input: input / PER_MILLION,
    output: output / PER_MILLION,
    cacheRead: cacheRead / PER_MILLION,
    cacheWrite: cacheWrite / PER_MILLION,
  });
}

const DEFAULT_HUD_FALLBACK_RATE = ratePer1M(5.4, 27.0, 0.54, 5.4);
const DEFAULT_DREAM_FALLBACK_RATE = ratePer1M(0.1, 0.5, 0.004, 0.1);

function makeRule({ id, patterns = [], exact = [], providers = [], matchProviderInModes = [], rates }) {
  return Object.freeze({
    id,
    patterns: Object.freeze([...patterns]),
    exact: Object.freeze([...exact]),
    providers: Object.freeze([...providers]),
    matchProviderInModes: Object.freeze([...matchProviderInModes]),
    input: rates.input,
    output: rates.output,
    cacheRead: rates.cacheRead,
    cacheWrite: rates.cacheWrite,
  });
}

// Order matters: more specific rules (e.g. gpt-6.1-terra) MUST precede broader rules (gpt-6).
const FALLBACK_MODEL_RATE_RULES = Object.freeze([
  makeRule({
    id: "local",
    patterns: ["mlx-vector-only", "local/"],
    exact: ["local"],
    providers: ["local"],
    matchProviderInModes: ["hud", "dream"],
    rates: ratePer1M(0, 0, 0, 0),
  }),
  makeRule({
    id: "muse-ember",
    patterns: ["muse-ember"],
    providers: ["muse"],
    matchProviderInModes: ["dream"],
    rates: ratePer1M(0.1, 0.5, 0.004, 0.1),
  }),
  makeRule({
    id: "muse-wonder",
    patterns: ["muse-wonder"],
    rates: ratePer1M(5.4, 27.0, 0.54, 5.4),
  }),
  makeRule({
    id: "deepseek-flash",
    patterns: ["deepseek-v4.1-flash", "deepseek-flash"],
    rates: ratePer1M(0.15, 0.6, 0.015, 0.15),
  }),
  makeRule({
    id: "gpt-6.1-terra",
    patterns: ["gpt-6.1-terra"],
    rates: ratePer1M(1.0, 5.0, 0.05, 1.0),
  }),
  makeRule({
    id: "flagship-2-10",
    patterns: ["gemini-4-neon", "gpt-6.2-sol", "gpt-6.1-sol", "gpt-6", "carbon", "argon"],
    exact: ["sol"],
    providers: ["antigravity"],
    matchProviderInModes: ["dream"],
    rates: ratePer1M(2.0, 10.0, 0.1, 2.0),
  }),
  makeRule({
    id: "hydrogen",
    patterns: ["hydrogen"],
    rates: ratePer1M(1.5, 7.5, 0.075, 1.5),
  }),
  makeRule({
    id: "opus",
    patterns: ["opus"],
    rates: ratePer1M(5.0, 25.0, 0.5, 6.25),
  }),
  makeRule({
    id: "sonnet",
    patterns: ["sonnet"],
    providers: ["claude"],
    matchProviderInModes: ["dream"],
    rates: ratePer1M(3.0, 15.0, 0.3, 3.75),
  }),
  makeRule({
    id: "haiku",
    patterns: ["haiku"],
    rates: ratePer1M(0.8, 4.0, 0.08, 1.0),
  }),
  makeRule({
    id: "magpie-pi",
    patterns: ["magpie"],
    exact: ["pi"],
    providers: ["pi"],
    matchProviderInModes: ["dream"],
    rates: ratePer1M(0.8, 4.0, 0.08, 0.8),
  }),
]);

function isValidRateNumber(v) {
  return typeof v === "number" && Number.isFinite(v) && v >= 0;
}

function sanitizeRateObject(candidate, fallback) {
  if (
    candidate &&
    typeof candidate === "object" &&
    isValidRateNumber(candidate.input) &&
    isValidRateNumber(candidate.output) &&
    isValidRateNumber(candidate.cacheRead) &&
    isValidRateNumber(candidate.cacheWrite)
  ) {
    return {
      input: candidate.input,
      output: candidate.output,
      cacheRead: candidate.cacheRead,
      cacheWrite: candidate.cacheWrite,
    };
  }
  return {
    input: fallback.input,
    output: fallback.output,
    cacheRead: fallback.cacheRead,
    cacheWrite: fallback.cacheWrite,
  };
}

function normalizeModelIdentifier(model) {
  if (typeof model !== "string") return "";
  let m = model.trim().toLowerCase();
  const bracket = m.indexOf("[");
  if (bracket !== -1) m = m.slice(0, bracket);
  return m.trim();
}

function normalizeProviderIdentifier(providerInstanceId) {
  return typeof providerInstanceId === "string" ? providerInstanceId.trim().toLowerCase() : "";
}

function ruleMatchesModel(rule, normalizedModel, bareModel) {
  if (!normalizedModel || !rule || typeof rule !== "object") return false;
  if (
    Array.isArray(rule.exact) &&
    rule.exact.some((k) => typeof k === "string" && k && (normalizedModel === k || bareModel === k))
  ) {
    return true;
  }
  if (
    Array.isArray(rule.patterns) &&
    rule.patterns.some((p) => typeof p === "string" && p && normalizedModel.includes(p))
  ) {
    return true;
  }
  return false;
}

function ruleMatchesProvider(rule, normalizedProvider, mode) {
  if (!normalizedProvider || !rule || typeof rule !== "object") return false;
  if (!Array.isArray(rule.matchProviderInModes) || !rule.matchProviderInModes.includes(mode)) {
    return false;
  }
  return Array.isArray(rule.providers) && rule.providers.includes(normalizedProvider);
}

function resolveFallbackModelRate(model, providerInstanceId, opts = {}) {
  const mode = opts && opts.mode === "dream" ? "dream" : "hud";
  const rules = Array.isArray(opts && opts.rules) ? opts.rules : FALLBACK_MODEL_RATE_RULES;
  const defaultRate = mode === "dream" ? DEFAULT_DREAM_FALLBACK_RATE : DEFAULT_HUD_FALLBACK_RATE;

  const m = normalizeModelIdentifier(model);
  const slash = m.lastIndexOf("/");
  const bare = slash !== -1 ? m.slice(slash + 1) : m;
  const prov = normalizeProviderIdentifier(providerInstanceId);

  // Pass 1: Match by explicit model identifier across all rules.
  if (m) {
    for (const rule of rules) {
      if (ruleMatchesModel(rule, m, bare)) {
        return sanitizeRateObject(rule, defaultRate);
      }
    }
  }

  // Pass 2: Match by provider identifier only for rules enabled in the active mode.
  if (prov) {
    for (const rule of rules) {
      if (ruleMatchesProvider(rule, prov, mode)) {
        return sanitizeRateObject(rule, defaultRate);
      }
    }
  }

  const fallback = sanitizeRateObject(defaultRate, DEFAULT_HUD_FALLBACK_RATE);
  if (mode === "hud") {
    return { ...fallback, isWonderFallback: true };
  }
  return fallback;
}

function cloneFallbackModelRateRules() {
  return FALLBACK_MODEL_RATE_RULES.map((rule) => ({
    id: rule.id,
    patterns: [...rule.patterns],
    exact: [...rule.exact],
    providers: [...rule.providers],
    matchProviderInModes: [...rule.matchProviderInModes],
    input: rule.input,
    output: rule.output,
    cacheRead: rule.cacheRead,
    cacheWrite: rule.cacheWrite,
  }));
}

module.exports = {
  FALLBACK_MODEL_RATE_RULES,
  DEFAULT_HUD_FALLBACK_RATE,
  DEFAULT_DREAM_FALLBACK_RATE,
  resolveFallbackModelRate,
  cloneFallbackModelRateRules,
  normalizeModelIdentifier,
};
