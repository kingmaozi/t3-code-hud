export const HUD_CSS_CORE = `
    .t3-hud-composer-spaced {
      padding-top: var(--t3-hud-composer-space, 29px) !important;
    }

    /* Hide T3's redundant right-sidebar quota & context sections while keeping React Fiber live */
    section:has(#thread-details-usage-heading),
    section:has(#thread-details-context-heading) {
      display: none !important;
    }

    #t3-hud-root {
      --hud-bg: color-mix(in srgb, var(--popover, #ffffff) 94%, transparent);
      --hud-bg-solid: var(--popover, #ffffff);
      --hud-fg: var(--foreground, #262626);
      --hud-muted: var(--muted-foreground, #737373);
      --hud-surface: var(--muted, #5d5d5d);
      --hud-border: var(--border, rgba(0, 0, 0, 0.1));
      --hud-hover: color-mix(in srgb, var(--foreground, #262626) 7%, transparent);
      --hud-shadow: 0 8px 30px rgba(0, 0, 0, 0.12), 0 1px 3px rgba(0, 0, 0, 0.06);
      --hud-glass-bg: color-mix(in srgb, var(--popover, #ffffff) 82%, transparent);
      --hud-glass-top: rgba(255, 255, 255, 0.65);
      --hud-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 8px 30px rgba(0, 0, 0, 0.11), 0 1px 3px rgba(0, 0, 0, 0.06);
      --hud-quota-glass-bg: color-mix(in srgb, var(--hud-bg-solid) 68%, transparent);
      --hud-quota-glass-border: color-mix(in srgb, var(--hud-fg) 22%, transparent);
      --hud-quota-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 4px 14px rgba(0, 0, 0, 0.1), 0 1px 3px rgba(0, 0, 0, 0.06);
      --hud-quota-glass-shadow-peak: inset 0 1px 0 var(--hud-glass-top), 0 0 0 1px color-mix(in srgb, var(--hud-fg) 8%, transparent), 0 8px 24px rgba(0, 0, 0, 0.16), 0 2px 6px rgba(0, 0, 0, 0.08);
      --hud-emerald: #5d5d5d;
      --hud-emerald-fill: var(--hud-fg);
      --hud-blue: #5d5d5d;
      --hud-blue-fill: var(--hud-fg);
      --hud-cyan: #5d5d5d;
      --hud-amber: #5d5d5d;
      --hud-amber-fill: var(--hud-fg);
      --hud-orange: #5d5d5d;
      --hud-orange-fill: var(--hud-fg);
      --hud-red: #5d5d5d;
      --hud-red-fill: var(--hud-fg);
      --hud-violet: #5d5d5d;
      font-family: -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      color: var(--hud-fg);
      pointer-events: none;
      position: fixed;
      inset: 0;
      z-index: 9990;
    }
    :is(.dark, [data-theme="dark"]) #t3-hud-root {
      --hud-bg: color-mix(in srgb, var(--popover, #141414) 94%, transparent);
      --hud-bg-solid: var(--popover, #141414);
      --hud-fg: var(--foreground, #f5f5f5);
      --hud-muted: var(--muted-foreground, #a3a3a3);
      --hud-surface: var(--muted, #222222);
      --hud-border: var(--border, rgba(255, 255, 255, 0.12));
      --hud-hover: color-mix(in srgb, var(--foreground, #f5f5f5) 9%, transparent);
      --hud-shadow: 0 14px 40px rgba(0, 0, 0, 0.55), 0 1px 3px rgba(0, 0, 0, 0.35);
      --hud-glass-bg: color-mix(in srgb, var(--popover, #141414) 82%, transparent);
      --hud-glass-top: rgba(255, 255, 255, 0.09);
      --hud-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 14px 40px rgba(0, 0, 0, 0.52), 0 1px 3px rgba(0, 0, 0, 0.32);
      --hud-quota-glass-bg: color-mix(in srgb, var(--hud-bg-solid) 62%, transparent);
      --hud-quota-glass-border: color-mix(in srgb, var(--hud-fg) 26%, transparent);
      --hud-quota-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 4px 14px rgba(0, 0, 0, 0.42), 0 1px 3px rgba(0, 0, 0, 0.3);
      --hud-quota-glass-shadow-peak: inset 0 1px 0 var(--hud-glass-top), 0 0 0 1px color-mix(in srgb, var(--hud-fg) 10%, transparent), 0 8px 24px rgba(0, 0, 0, 0.55), 0 2px 6px rgba(0, 0, 0, 0.35);
      --hud-emerald: #5d5d5d;
      --hud-blue: #5d5d5d;
      --hud-cyan: #5d5d5d;
      --hud-amber: #5d5d5d;
      --hud-orange: #5d5d5d;
      --hud-red: #5d5d5d;
      --hud-violet: #5d5d5d;
    }

    #t3-hud-topbar {
      box-sizing: border-box;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      display: inline-flex;
      align-items: center;
      gap: 2px;
      height: 25px;
      padding: 0 7px;
      border-radius: 999px;
      background: var(--hud-glass-bg);
      backdrop-filter: blur(18px) saturate(155%);
      -webkit-backdrop-filter: blur(18px) saturate(155%);
      border: 1px solid var(--hud-border);
      box-shadow: inset 0 1px 0 var(--hud-glass-top), 0 2px 10px rgba(0, 0, 0, 0.06);
      font-size: 11.5px;
      line-height: 1;
      user-select: none;
      transition: opacity 0.15s ease, transform 0.24s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.2s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.24s cubic-bezier(0.22, 1, 0.36, 1);
      max-width: calc(100vw - 80px);
      z-index: 30;
    }
    #t3-hud-topbar:hover {
      border-color: color-mix(in srgb, var(--hud-fg) 20%, var(--hud-border));
      box-shadow: inset 0 1px 0 var(--hud-glass-top), 0 6px 20px rgba(0, 0, 0, 0.09);
    }
    #t3-hud-header-tools, #t3-hud-context-control {
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      z-index: 30;
      align-items: center;
    }
    #t3-hud-header-tools { display: flex; gap: 4px; height: 32px; }
    #t3-hud-header-tools.is-compact #t3-hud-branch { display: none; }
    #t3-hud-header-tools.is-quota-only #t3-hud-git-btn { display: none; }
    #t3-hud-header-tools.has-no-rings #t3-hud-quota-rings { display: none; }
    #t3-hud-context-control { display: inline-flex; justify-content: center; width: 22px; height: 28px; border: 0; padding: 0; background: transparent; color: var(--hud-fg); cursor: pointer; }
    #t3-hud-header-tools.is-hidden, #t3-hud-context-control.is-hidden { display: none !important; }
    #t3-hud-quota-rings { display: inline-flex; align-items: center; gap: 4px; }
    #t3-hud-quota-rings:empty { display: none; }
    .t3-hud-quota-ring { position: relative; box-sizing: border-box; display: inline-flex; flex: 0 0 32px; align-items: center; justify-content: center; width: 32px; height: 32px; border: 1px solid transparent; padding: 0; color: var(--hud-fg); background: transparent; box-shadow: none; backdrop-filter: none; -webkit-backdrop-filter: none; cursor: pointer; border-radius: 50%; transition: background .2s ease, border-color .24s ease, box-shadow .24s ease; }
    .t3-hud-quota-ring:hover, .t3-hud-quota-ring:focus-visible, #t3-hud-context-control:hover, #t3-hud-context-control:focus-visible { background: var(--hud-hover); outline: 2px solid transparent; }
    .t3-hud-quota-ring > svg { width: 100%; height: 100%; transform: rotate(-90deg); overflow: visible; }
    .t3-hud-provider-logo { position: absolute; display: inline-flex; align-items: center; justify-content: center; width: 12px; height: 12px; font-size: 9px; font-weight: 700; line-height: 1; }
    .t3-hud-provider-logo.is-dual { width: 15px; height: 15px; }
    .t3-hud-quota-ring.is-triple .t3-hud-provider-logo { width: 10px; height: 10px; font-size: 8px; }
    .t3-hud-quota-ring.is-triple .t3-hud-provider-logo.is-dual { width: 12px; height: 12px; }
    .t3-hud-provider-logo svg { width: 100%; height: 100%; }
    .t3-hud-quota-ring .quota-arc { transition: stroke-dashoffset .25s ease, stroke-width .24s ease; }
    .t3-hud-quota-ring .quota-track, .t3-hud-quota-ring .quota-manual-track { transition: stroke-width .24s ease; }
    .t3-hud-quota-ring[data-hud-quota-running="true"] {
      background: var(--hud-quota-glass-bg);
      border-color: var(--hud-quota-glass-border);
      box-shadow: var(--hud-quota-glass-shadow);
      backdrop-filter: blur(12px) saturate(170%);
      -webkit-backdrop-filter: blur(12px) saturate(170%);
      animation: t3-hud-quota-breathe 2.2s ease-in-out infinite;
    }
    .t3-hud-quota-ring[data-hud-quota-running="true"] .quota-outer-arc,
    .t3-hud-quota-ring[data-hud-quota-running="true"] .quota-outer-track { stroke-width: 3.1; }
    .t3-hud-quota-ring.is-triple[data-hud-quota-running="true"] .quota-outer-arc,
    .t3-hud-quota-ring.is-triple[data-hud-quota-running="true"] .quota-outer-track { stroke-width: 2.7; }
    @keyframes t3-hud-quota-breathe {
      0%, 100% { box-shadow: var(--hud-quota-glass-shadow); }
      50% { box-shadow: var(--hud-quota-glass-shadow-peak); }
    }

    .t3-qcard-hdr { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 12px; }
    .t3-qcard-title { font-size: 13px; font-weight: 650; color: var(--hud-fg); letter-spacing: -0.01em; }
    .t3-qcard-badge { flex: none; padding: 2px 8px; border-radius: 999px; border: 1px solid color-mix(in srgb, var(--hud-border) 78%, transparent); background: color-mix(in srgb, var(--hud-fg) 7%, transparent); box-shadow: inset 0 1px 0 var(--hud-glass-top); color: var(--hud-muted); font-size: 10.5px; font-weight: 500; animation: t3HudGlassBreath 3.2s ease-in-out infinite; }
    .t3-qcard-win { margin-bottom: 12px; padding: 10px 11px; border-radius: 11px; border: 1px solid color-mix(in srgb, var(--hud-border) 82%, transparent); background: color-mix(in srgb, var(--hud-bg-solid) 64%, transparent); box-shadow: inset 0 1px 0 var(--hud-glass-top); transition: transform 0.22s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.2s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.22s cubic-bezier(0.22, 1, 0.36, 1); }
    .t3-qcard-win:hover { transform: translateY(-1px); border-color: color-mix(in srgb, var(--hud-fg) 18%, var(--hud-border)); }
    .t3-qcard-win:last-child { margin-bottom: 0; }
    .t3-qcard-row { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; margin-bottom: 6px; font-size: 12px; }
    .t3-qcard-lbl { color: var(--hud-fg); font-weight: 500; }
    .t3-qcard-pct { font-variant-numeric: tabular-nums; font-weight: 700; font-size: 12.5px; }
    .t3-qcard-pct.ok { color: #16a34a; }
    .t3-qcard-pct.plenty { color: #00c896; }
    .t3-qcard-pct.mid { color: #d97706; }
    .t3-qcard-pct.err { color: #dc2626; }
    .t3-qcard-track { position: relative; height: 5px; border-radius: 999px; background: color-mix(in srgb, var(--hud-fg) 10%, transparent); overflow: visible; }
    .t3-qcard-fill { height: 100%; border-radius: 999px; transition: width .22s ease; }
    .t3-qcard-fill.ok { background: #16a34a; }
    .t3-qcard-fill.plenty { background: #00c896; }
    .t3-qcard-fill.mid { background: #d97706; }
    .t3-qcard-fill.err { background: #dc2626; }
    .t3-qcard-pace-tick { position: absolute; top: -2px; width: 2px; height: 9px; margin-left: -1px; border-radius: 1px; background: var(--hud-fg, #111827); opacity: .65; pointer-events: none; z-index: 2; }
    .t3-qcard-meta { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 6px; font-size: 11px; color: var(--hud-muted); font-variant-numeric: tabular-nums; }
    .t3-qcard-manual-empty { display: flex; flex-direction: column; gap: 10px; }
    .t3-qcard-manual-hint { font-size: 11.5px; line-height: 1.45; color: var(--hud-muted); }
    .t3-qcard-manual-bar { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 10px; padding-top: 9px; border-top: 1px solid var(--hud-border); }
    .t3-qcard-manual-status { font-size: 10.5px; color: var(--hud-muted); line-height: 1.3; min-width: 0; }
    .t3-qcard-manual-btn { flex: none; padding: 3px 9px; border-radius: 7px; border: 1px solid var(--hud-border); background: color-mix(in srgb, var(--hud-fg) 6%, transparent); box-shadow: inset 0 1px 0 var(--hud-glass-top); color: var(--hud-fg); font: inherit; font-size: 11px; font-weight: 500; cursor: pointer; white-space: nowrap; transition: background 0.16s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.16s cubic-bezier(0.22, 1, 0.36, 1), transform 0.18s cubic-bezier(0.22, 1, 0.36, 1), opacity 0.12s ease; }
    .t3-qcard-manual-btn:hover:not(:disabled) { background: var(--hud-hover); border-color: color-mix(in srgb, var(--hud-fg) 22%, var(--hud-border)); transform: translateY(-0.5px); }
    .t3-qcard-manual-btn:focus-visible { outline: 2px solid var(--hud-fg); outline-offset: 1px; }
    .t3-qcard-manual-btn:disabled { opacity: 0.52; cursor: not-allowed; }
    .t3-qcard-manual-btn.is-primary { align-self: flex-start; padding: 5px 12px; }
    .t3-qcard-manual-error { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 6px; margin-top: 8px; padding: 6px 8px; border-radius: 6px; background: color-mix(in srgb, #dc2626 10%, transparent); border: 1px solid color-mix(in srgb, #dc2626 28%, transparent); color: #dc2626; font-size: 11px; line-height: 1.4; word-break: break-word; }
    .t3-qcard-manual-empty .t3-qcard-manual-error { margin-top: 0; }
    .t3-qcard-manual-error-code { font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 10px; font-weight: 650; }
    .t3-qcard-manual-error-msg { color: var(--hud-fg); }
    #t3-hud-topbar.is-hidden {
      display: none !important;
    }

    .t3-hud-metric {
      display: inline-flex;
      flex: none;
      align-items: center;
      gap: 4px;
      height: 20px;
      padding: 0 5.5px;
      border-radius: 999px;
      color: var(--hud-fg);
      font-variant-numeric: tabular-nums;
      white-space: nowrap;
      cursor: default;
      transition: background 0.12s ease;
    }
    .t3-hud-metric[data-hud-stats-trigger] {
      border: 0;
      background: transparent;
      font: inherit;
      cursor: pointer;
    }
    .t3-hud-metric[data-hud-stats-trigger]:focus-visible,
    .t3-hud-settings-button:focus-visible,
    .t3-hud-update-button:focus-visible,
    .t3-hud-update-release:focus-visible {
      outline: 2px solid var(--hud-fg);
      outline-offset: 1px;
    }
    .t3-hud-ring-svg {
      width: 14px;
      height: 14px;
      display: block;
      flex: none;
      transform: rotate(-90deg);
    }
    .t3-ctx-bar-track {
      height: 5px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 7%, transparent);
      overflow: hidden;
      margin: 9px 0 10px 0;
    }
    .t3-ctx-bar-fill {
      height: 100%;
      border-radius: 999px;
      background: var(--hud-fg);
      transition: width 0.25s ease, background 0.2s ease;
    }
    .t3-ctx-bar-fill.mid { background: var(--hud-amber-fill); }
    .t3-ctx-bar-fill.warn { background: var(--hud-orange-fill); }
    .t3-ctx-bar-fill.err { background: var(--hud-red-fill); }
    .t3-cache-bar-fill { background: var(--hud-emerald-fill); }
    .t3-cache-bar-fill.mid { background: var(--hud-cyan); }
    .t3-cache-bar-fill.low { background: var(--hud-amber-fill); }
    #t3-hud-ring-arc {
      transition: stroke-dashoffset 0.25s ease, stroke 0.2s ease;
    }
    .t3-ctx-heading, .t3-ctx-summary {
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 8px;
      font-variant-numeric: tabular-nums;
    }
    .t3-ctx-heading { font-size: 11px; }
    .t3-ctx-heading > span { color: var(--hud-muted); }
    .t3-ctx-title { font-size: 12px; font-weight: 560; color: var(--hud-fg) !important; white-space: nowrap; }
    .t3-ctx-mono { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; font-variant-numeric: tabular-nums; white-space: nowrap; }
    .t3-ctx-mono.is-strong { font-size: 11.5px; font-weight: 560; color: var(--hud-fg) !important; }
    .t3-ctx-summary { margin-top: 7px; font-size: 11.5px; }
    .t3-ctx-summary > span:first-child { color: var(--hud-muted); }
    .t3-ctx-summary > span:last-child { font-weight: 600; }
    .t3-cache-bar-track { margin-bottom: 0; }
    .t3-hud-tok-wrap {
      display: inline-flex;
      align-items: center;
      gap: 4px;
    }
    .t3-hud-tok-icon {
      width: 12px;
      height: 12px;
      flex: none;
      color: var(--hud-muted);
    }
    #t3-hud-cost {
      display: inline-flex;
      align-items: center;
      gap: 4px;
    }
    .t3-hud-sub-badge {
      color: var(--hud-violet);
      background: color-mix(in srgb, var(--hud-violet) 11%, transparent);
      padding: 0 5px;
      border-radius: 999px;
      font-size: 11px;
      line-height: 17px;
    }
    .t3-hud-quota-track {
      width: 26px;
      height: 4.5px;
      flex: none;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 11%, transparent);
      overflow: hidden;
    }
    .t3-hud-metric:hover {
      background: var(--hud-hover);
    }
    .t3-hud-metric .lbl {
      color: var(--hud-muted);
      font-size: 10.5px;
    }
    .t3-hud-metric .val {
      font-weight: 500;
    }
    .t3-hud-sep {
      width: 1px;
      height: 12px;
      background: var(--hud-border);
      margin: 0 1px;
      flex: none;
    }

    .t3-hud-dot {
      width: 6px;
      height: 6px;
      border-radius: 999px;
      background: var(--hud-muted);
      flex: none;
    }
    .t3-hud-dot.running {
      background: #10b981;
      box-shadow: 0 0 0 0 rgba(16, 185, 129, 0.52), 0 0 6px rgba(16, 185, 129, 0.42);
      animation: t3HudBreath 1.6s ease-in-out infinite;
    }
    html.dark .t3-hud-dot.running,
    #t3-hud-root[data-theme="dark"] .t3-hud-dot.running {
      background: #34d399;
    }
    .t3-hud-dot.ready {
      background: var(--hud-fg);
      animation: none;
    }
    @keyframes t3HudBreath {
      0%, 100% {
        box-shadow: 0 0 0 0 rgba(16, 185, 129, 0.52), 0 0 6px rgba(16, 185, 129, 0.42);
        transform: scale(1);
        opacity: 1;
      }
      50% {
        box-shadow: 0 0 0 4.5px rgba(16, 185, 129, 0), 0 0 10px rgba(16, 185, 129, 0.22);
        transform: scale(1.1);
        opacity: 0.85;
      }
    }
    @media (prefers-reduced-motion: reduce) {
      .t3-hud-dot.running {
        animation: none;
        box-shadow: 0 0 6px rgba(16, 185, 129, 0.42);
      }
      .t3-hud-quota-ring[data-hud-quota-running="true"] { animation: none !important; }
      .t3-hud-quota-ring .quota-arc, .t3-hud-quota-ring .quota-track, .t3-hud-quota-ring .quota-manual-track { transition: none !important; }
    }

    #t3-hud-git-btn {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      height: 21px;
      padding: 0 7px;
      border-radius: 5px;
      border: 0;
      background: transparent;
      color: var(--hud-fg);
      font: inherit;
      font-size: 11.5px;
      font-weight: 500;
      cursor: pointer;
      white-space: nowrap;
      transition: background 0.12s ease, color 0.12s ease;
    }
    #t3-hud-git-btn:hover {
      background: var(--hud-hover);
    }
    #t3-hud-git-btn.active {
      background: color-mix(in srgb, var(--hud-blue) 11%, transparent);
      color: var(--hud-blue);
    }
    #t3-hud-git-btn:hover .t3-git-symbol,
    #t3-hud-git-btn.active .t3-git-symbol {
      color: var(--hud-blue);
    }
    .t3-hud-branch-text {
      max-width: 110px;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-hud-dirty-dot {
      font-size: 10px;
      padding: 1px 4px;
      border-radius: 4px;
      background: color-mix(in srgb, var(--hud-amber) 12%, transparent);
      color: var(--hud-amber);
      font-variant-numeric: tabular-nums;
    }

    /* Hover breakdown card above bottom HUD capsule */
    #t3-hud-popover {
      box-sizing: border-box;
      pointer-events: none;
      position: fixed;
      width: 324px;
      max-width: calc(100vw - 24px);
      padding: 10px 12px;
      border-radius: 14px;
      background: var(--hud-glass-bg);
      backdrop-filter: blur(18px) saturate(155%);
      -webkit-backdrop-filter: blur(18px) saturate(155%);
      border: 1px solid var(--hud-border);
      box-shadow: var(--hud-glass-shadow);
      font-size: 11.5px;
      line-height: 1.5;
      opacity: 0;
      visibility: hidden;
      overflow-y: auto;
      transform: translateY(3px);
      transition: opacity 0.18s cubic-bezier(0.22, 1, 0.36, 1), transform 0.22s cubic-bezier(0.22, 1, 0.36, 1);
      z-index: 60;
    }
    #t3-hud-popover.is-context-compact {
      padding: 10px 13px;
      border-radius: 10px;
    }
    #t3-hud-popover.visible {
      opacity: 1;
      visibility: visible;
      transform: translateY(0);
      pointer-events: auto;
    }
    .t3-pop-sec-hdr {
      font-size: 10.5px;
      font-weight: 600;
      color: var(--hud-muted);
      margin-top: 7px;
      margin-bottom: 3px;
      padding-top: 6px;
      border-top: 1px solid var(--hud-border);
      display: flex;
      justify-content: space-between;
      align-items: center;
    }
    [data-t3-hud-version] .t3-pop-sec-hdr {
      flex-wrap: wrap;
      gap: 4px 8px;
    }
    .t3-hud-version-label {
      display: inline-flex;
      align-items: center;
      gap: 6px;
    }
    .t3-hud-version-actions, .t3-hud-update-info {
      display: flex;
      align-items: center;
      gap: 8px;
    }
    .t3-hud-version-actions {
      max-width: 100%;
      margin-inline-start: auto;
      font-variant-numeric: tabular-nums;
    }
    .t3-hud-version-actions > span {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-hud-update-info {
      justify-content: space-between;
      color: var(--hud-muted);
      font-size: 10.5px;
    }
    .t3-hud-update-info > :not(:empty):not([hidden]) { margin-top: 3px; }
    .t3-hud-update-release {
      color: var(--hud-fg);
      text-decoration: underline;
      text-underline-offset: 2px;
      white-space: nowrap;
    }
    .t3-hud-update-button[aria-disabled="true"] { cursor: default; opacity: 0.6; }
    .t3-quota-row {
      display: grid;
      grid-template-columns: minmax(0, 1.35fr) minmax(48px, 0.8fr) auto;
      align-items: center;
      gap: 8px;
      padding: 2px 0;
      font-variant-numeric: tabular-nums;
    }
    .t3-quota-lbl {
      color: var(--hud-muted);
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 11px;
    }
    .t3-quota-track {
      height: 6px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 12%, transparent);
      overflow: hidden;
    }
    .t3-quota-fill, #t3-hud-quota-bar {
      height: 100%;
      border-radius: 999px;
      background: var(--hud-emerald-fill);
      transition: width 0.25s ease, background 0.2s ease;
    }
    .t3-quota-fill.ok, #t3-hud-quota-bar.ok { background: #16a34a; }
    .t3-quota-fill.plenty, #t3-hud-quota-bar.plenty { background: #00c896; }
    .t3-quota-fill.mid, #t3-hud-quota-bar.mid { background: var(--hud-amber-fill); }
    .t3-quota-fill.warn, #t3-hud-quota-bar.warn { background: var(--hud-orange-fill); }
    .t3-quota-fill.err, #t3-hud-quota-bar.err { background: var(--hud-red-fill); }
    .t3-quota-val {
      font-weight: 500;
      font-size: 11px;
      text-align: right;
      min-width: 32px;
    }
    .t3-quota-val, #t3-hud-quota { color: var(--hud-emerald); }
    .t3-quota-val.ok, #t3-hud-quota.ok { color: #16a34a; }
    .t3-quota-val.plenty, #t3-hud-quota.plenty { color: #00c896; }
    .t3-quota-val.mid, #t3-hud-quota.mid { color: var(--hud-amber); }
    .t3-quota-val.warn, #t3-hud-quota.warn { color: var(--hud-orange); }
    .t3-quota-val.err, #t3-hud-quota.err { color: var(--hud-red); }
    .t3-pop-title {
      font-weight: 600;
      font-size: 12px;
      margin-bottom: 6px;
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 8px;
      border-bottom: 1px solid var(--hud-border);
      padding-bottom: 5px;
    }
    .t3-pop-row {
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 8px;
      padding: 1.5px 0;
      font-variant-numeric: tabular-nums;
    }
    .t3-pop-row span:first-child {
      color: var(--hud-muted);
    }
    .t3-pop-row span:last-child {
      font-weight: 500;
    }
    .t3-lang-switch, .t3-hud-update-button, .t3-hud-settings-button {
      border: 1px solid var(--hud-border);
      background: var(--hud-surface);
      color: var(--hud-fg);
      font: inherit;
      font-size: 10.5px;
      font-weight: 600;
      padding: 2px 7px;
      border-radius: 999px;
      cursor: pointer;
      flex: none;
      line-height: 1.2;
      transition: background 0.12s ease;
    }
    .t3-hud-settings-button {
      display: inline-flex;
      align-items: center;
      gap: 4px;
    }
    .t3-hud-settings-button svg { flex: none; }
    .t3-lang-switch:hover, .t3-hud-settings-button:hover, .t3-hud-update-button:not([aria-disabled="true"]):hover {
      background: var(--hud-hover);
    }

    /* Non-modal, draggable Git Graph window. Host dialogs always take priority. */
    #t3-hud-git-drawer {
      --git-graph-width: 52px;
      --git-columns: var(--git-graph-width) minmax(0, 1fr) 112px 112px 88px;
      --git-lane-bg: color-mix(in srgb, var(--hud-fg) 2%, var(--hud-bg-solid));
      box-sizing: border-box;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      width: min(920px, calc(100vw - 48px));
      height: min(600px, calc(100vh - 96px));
      left: calc((100vw - min(920px, calc(100vw - 48px))) / 2);
      top: calc((100vh - min(600px, calc(100vh - 96px))) / 2);
      display: flex;
      flex-direction: column;
      border-radius: 14px;
      background: var(--hud-bg-solid);
      border: 1px solid var(--hud-border);
      box-shadow: var(--hud-shadow);
      overflow: hidden;
      z-index: 9995;
      transition: opacity 0.15s ease, visibility 0.15s ease;
    }
    #t3-hud-git-drawer * {
      box-sizing: border-box;
    }
    #t3-hud-git-drawer.closed,
    #t3-hud-git-drawer.occluded {
      visibility: hidden;
      opacity: 0;
      pointer-events: none;
    }
    @keyframes t3HudGlassBreath {
      0%, 100% {
        box-shadow: inset 0 1px 0 var(--hud-glass-top, rgba(255, 255, 255, 0.65)), 0 0 0 1px color-mix(in srgb, var(--hud-fg) 6%, transparent);
      }
      50% {
        box-shadow: inset 0 1px 0 var(--hud-glass-top, rgba(255, 255, 255, 0.65)), 0 0 0 2.5px color-mix(in srgb, var(--hud-fg) 4%, transparent), 0 4px 14px color-mix(in srgb, var(--hud-fg) 5%, transparent);
      }
    }
    @media (prefers-reduced-motion: reduce) {
      .t3-qcard-badge {
        animation: none !important;
      }
      .t3-qcard-win,
      .t3-qcard-win:hover,
      .t3-qcard-manual-btn,
      .t3-qcard-manual-btn:hover,
      .t3-commit-summary-card,
      .t3-commit-summary-card:hover,
      #t3-hud-topbar,
      #t3-hud-topbar:hover {
        transition: none !important;
        transform: none !important;
      }
    }
`;
