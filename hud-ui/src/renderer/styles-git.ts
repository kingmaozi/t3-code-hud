export const HUD_CSS_GIT = `
    .t3-insights-list {
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .t3-insight-item {
      padding: 6px 8px;
      border-radius: 6px;
      border: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-surface) 42%, var(--hud-bg-solid));
    }
    .t3-insight-item-hdr {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
    }
    .t3-insight-tag {
      flex: none;
      display: inline-flex;
      align-items: center;
      height: 17px;
      padding: 0 6px;
      border-radius: 4px;
      font-size: 10px;
      font-weight: 600;
      white-space: nowrap;
      border: 1px solid var(--hud-border);
    }
    .t3-insight-tag.over-defensive {
      background: rgba(217, 119, 6, 0.12);
      border-color: rgba(217, 119, 6, 0.32);
      color: #b45309;
    }
    html.dark .t3-insight-tag.over-defensive,
    #t3-hud-root[data-theme="dark"] .t3-insight-tag.over-defensive {
      background: rgba(251, 191, 36, 0.14);
      border-color: rgba(251, 191, 36, 0.34);
      color: #fbbf24;
    }
    .t3-insight-tag.optimizable {
      background: rgba(100, 116, 139, 0.11);
      border-color: rgba(100, 116, 139, 0.28);
      color: #475569;
    }
    html.dark .t3-insight-tag.optimizable,
    #t3-hud-root[data-theme="dark"] .t3-insight-tag.optimizable {
      background: rgba(148, 163, 184, 0.14);
      border-color: rgba(148, 163, 184, 0.30);
      color: #cbd5e1;
    }
    .t3-insight-item-title {
      flex: 1;
      min-width: 0;
      font-size: 11.5px;
      font-weight: 600;
      color: var(--hud-fg);
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-insight-item-cnt {
      flex: none;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10px;
      color: var(--hud-muted);
      padding: 0 5px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 6%, transparent);
    }
    .t3-insight-detail {
      margin-top: 3px;
      font-size: 10.5px;
      line-height: 1.45;
      color: var(--hud-muted);
      word-break: break-word;
    }
    .t3-insight-locs {
      display: flex;
      flex-wrap: wrap;
      gap: 4px 6px;
      margin-top: 5px;
    }
    .t3-insight-loc-btn {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      max-width: 100%;
      padding: 2px 7px;
      border-radius: 5px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10px;
      line-height: 1.35;
      cursor: pointer;
      transition: background 0.1s ease, border-color 0.1s ease;
    }
    .t3-insight-loc-btn:hover {
      background: var(--hud-hover);
      border-color: color-mix(in srgb, var(--hud-fg) 30%, var(--hud-border));
    }
    .t3-insight-loc-btn.is-active {
      border-color: var(--hud-fg);
      background: color-mix(in srgb, var(--hud-fg) 9%, var(--hud-bg-solid));
    }
    .t3-insight-loc-ref {
      flex: none;
      font-weight: 600;
      white-space: nowrap;
    }
    .t3-insight-loc-snippet {
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      color: var(--hud-muted);
      max-width: 240px;
    }
    .t3-insight-loc-btn:focus-visible,
    .t3-commit-file:focus-visible,
    .t3-git-branch-diff-pill:focus-visible {
      outline: 2px solid var(--hud-fg);
      outline-offset: 1px;
    }
    .t3-commit-files {
      display: flex;
      flex-direction: column;
      gap: 1px;
    }
    .t3-commit-file {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      width: 100%;
      padding: 3px 6px;
      border-radius: 5px;
      border: 1px solid transparent;
      background: transparent;
      color: inherit;
      text-align: left;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11px;
      cursor: pointer;
      transition: background 0.1s ease, border-color 0.1s ease;
    }
    .t3-commit-file:hover {
      background: var(--hud-hover);
    }
    .t3-commit-file.is-active {
      background: var(--hud-hover);
      border-color: color-mix(in srgb, var(--hud-fg) 32%, transparent);
    }
    .t3-commit-file-left {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
      flex: 1;
    }
    .t3-file-cat-badge {
      flex: none;
      display: inline-flex;
      align-items: center;
      height: 16px;
      padding: 0 5px;
      border-radius: 4px;
      font-family: -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      font-size: 9.5px;
      font-weight: 600;
      white-space: nowrap;
      border: 1px solid var(--hud-border);
    }
    .t3-file-cat-badge.code {
      background: color-mix(in srgb, var(--hud-fg) 7%, transparent);
      color: var(--hud-fg);
    }
    .t3-file-cat-badge.test {
      background: transparent;
      color: var(--hud-muted);
    }
    .t3-commit-file-path {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      min-width: 0;
    }
    .t3-commit-file-right {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      flex: none;
      font-variant-numeric: tabular-nums;
    }
    .t3-file-insight-badge {
      display: inline-flex;
      align-items: center;
      height: 16px;
      padding: 0 5px;
      border-radius: 999px;
      border: 1px solid rgba(217, 119, 6, 0.30);
      background: rgba(217, 119, 6, 0.10);
      color: #b45309;
      font-family: -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      font-size: 9.5px;
      font-weight: 600;
      white-space: nowrap;
    }
    html.dark .t3-file-insight-badge,
    #t3-hud-root[data-theme="dark"] .t3-file-insight-badge {
      border-color: rgba(251, 191, 36, 0.32);
      background: rgba(251, 191, 36, 0.13);
      color: #fbbf24;
    }
    .t3-diff-add { color: #059669; }
    .t3-diff-del { color: #dc2626; }
    html.dark .t3-diff-add,
    #t3-hud-root[data-theme="dark"] .t3-diff-add { color: #34d399; }
    html.dark .t3-diff-del,
    #t3-hud-root[data-theme="dark"] .t3-diff-del { color: #f87171; }
    .t3-patch-box {
      margin-top: 8px;
      padding: 4px 0;
      border-radius: 8px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10.5px;
      line-height: 1.48;
      overflow-x: auto;
    }
    .t3-patch-file {
      border-left: 2px solid transparent;
      transition: background 0.12s ease, border-color 0.12s ease;
    }
    .t3-patch-file + .t3-patch-file {
      border-top: 1px solid var(--hud-border);
      margin-top: 4px;
      padding-top: 4px;
    }
    .t3-patch-file.is-highlighted {
      border-left-color: var(--hud-fg);
      background: color-mix(in srgb, var(--hud-fg) 2.5%, transparent);
    }
    .t3-patch-line {
      display: block;
      padding: 0 10px;
      white-space: pre;
      min-height: 1.48em;
    }
    .t3-patch-line.t3-diff-add {
      background: rgba(5, 150, 105, 0.08);
    }
    .t3-patch-line.t3-diff-del {
      background: rgba(220, 38, 38, 0.08);
    }
    html.dark .t3-patch-line.t3-diff-add,
    #t3-hud-root[data-theme="dark"] .t3-patch-line.t3-diff-add {
      background: rgba(52, 211, 153, 0.12);
    }
    html.dark .t3-patch-line.t3-diff-del,
    #t3-hud-root[data-theme="dark"] .t3-patch-line.t3-diff-del {
      background: rgba(248, 113, 113, 0.12);
    }
    .t3-patch-hunk {
      color: var(--hud-muted);
      background: color-mix(in srgb, var(--hud-fg) 4%, transparent);
    }
    .t3-patch-meta {
      color: var(--hud-muted);
      font-weight: 600;
    }
    .t3-patch-line.is-line-highlighted {
      box-shadow: inset 3px 0 0 var(--hud-fg);
      background: color-mix(in srgb, var(--hud-fg) 10%, transparent);
    }
    .t3-empty-msg {
      padding: 28px 16px;
      text-align: center;
      color: var(--hud-muted);
      font-size: 12px;
    }
    @media (max-width: 679px) {
      #t3-hud-git-drawer {
        --git-columns: var(--git-graph-width) minmax(0, 1fr) 96px 72px;
      }
      .t3-git-repo-state,
      .t3-git-row > .t3-git-author,
      .t3-git-table-head > .t3-git-author {
        display: none;
      }
      .t3-git-hdr { padding: 0 10px; }
      .t3-git-hdr-left { gap: 6px; }
      .t3-git-hdr-actions { gap: 2px; }
      .t3-git-branch-diff-bar { padding: 5px 10px; }
      .t3-git-branch-diff-pill { max-width: 100%; }
      .t3-git-branch-diff-hint { display: none; }
      .t3-git-main-cell { padding: 0 9px; gap: 5px; }
      .t3-git-date, .t3-git-sha { padding: 0 9px; font-size: 11px; }
      .t3-git-refs { max-width: 55%; }
      .t3-git-ref { max-width: 95px; font-size: 10px; }
      .t3-git-ref:nth-child(n+2) { display: none; }
      #t3-hud-topbar { max-width: calc(100vw - 24px); }
      #t3-hud-quota-item, #t3-hud-quota-sep { display: none !important; }
      #t3-hud-cache-lbl { display: none; }
    }
    @media (max-width: 559px) {
      .t3-hud-compact-hide { display: none; }
      #t3-hud-dirty { display: none !important; }
      #t3-hud-topbar { font-size: 10.5px; padding: 0 5px; gap: 0; }
      .t3-hud-metric { padding: 0 4px; }
      #t3-hud-git-btn { font-size: 10.5px; padding: 0 5px; }
    }
    @media (max-width: 399px) {
      #t3-hud-git-drawer {
        width: calc(100vw - 24px);
        left: 12px;
        --git-columns: var(--git-graph-width) minmax(0, 1fr) 80px 62px;
      }
      .t3-git-hdr-left .t3-git-symbol { display: none; }
      .t3-git-date, .t3-git-sha { padding: 0 5px; font-size: 10px; }
    }
    /* OpenAI monochrome chrome. Quota is the sole semantic-color exception. */
    #t3-hud-root{--hud-bg:#fff;--hud-bg-solid:#fff;--hud-fg:#0d0d0d;--hud-muted:#5d5d5d;--hud-surface:#f7f7f8;--hud-border:#ececec;--hud-hover:rgba(0,0,0,.04);--hud-emerald:var(--hud-fg);--hud-blue:var(--hud-fg);--hud-cyan:var(--hud-fg);--hud-amber:var(--hud-muted);--hud-orange:var(--hud-fg);--hud-red:var(--hud-fg);--hud-violet:var(--hud-fg);--hud-emerald-fill:var(--hud-fg);--hud-blue-fill:var(--hud-fg);--hud-amber-fill:var(--hud-fg);--hud-orange-fill:var(--hud-fg);--hud-red-fill:var(--hud-fg)}
    .t3-hud-composer-spaced{padding-top:var(--t3-hud-composer-space,29px)!important}
    #t3-hud-topbar{height:27px;padding:0 7px;border-radius:8px;background:var(--hud-bg-solid);backdrop-filter:none;-webkit-backdrop-filter:none;box-shadow:0 1px 3px #00000005;font-size:10px}
    #t3-hud-git-btn{font-size:10px}.t3-hud-sub-badge{background:var(--hud-surface);color:var(--hud-muted)}#t3-hud-git-btn.active{background:var(--hud-fg);color:var(--hud-bg-solid)}#t3-hud-git-btn.active .t3-git-symbol{color:inherit}
    #t3-hud-root .t3-quota-fill,#t3-hud-root #t3-hud-quota-bar{background:#16a34a}#t3-hud-root .t3-quota-val,#t3-hud-root #t3-hud-quota{color:#16a34a}
    #t3-hud-root .t3-quota-fill.plenty,#t3-hud-root #t3-hud-quota-bar.plenty{background:#00c896}#t3-hud-root .t3-quota-val.plenty,#t3-hud-root #t3-hud-quota.plenty{color:#00c896}
    #t3-hud-root .t3-quota-fill.mid,#t3-hud-root .t3-quota-fill.warn,#t3-hud-root #t3-hud-quota-bar.mid,#t3-hud-root #t3-hud-quota-bar.warn{background:#d97706}#t3-hud-root .t3-quota-val.mid,#t3-hud-root .t3-quota-val.warn,#t3-hud-root #t3-hud-quota.mid,#t3-hud-root #t3-hud-quota.warn{color:#d97706}
    #t3-hud-root .t3-quota-fill.err,#t3-hud-root #t3-hud-quota-bar.err{background:#dc2626}#t3-hud-root .t3-quota-val.err,#t3-hud-root #t3-hud-quota.err{color:#dc2626}
    #t3-hud-root :is(.t3-diff-add,.t3-diff-del,.t3-patch-hunk){color:var(--hud-fg)}#t3-hud-root .t3-diff-add{font-weight:600}#t3-hud-root .t3-diff-del{opacity:.65}
    #t3-hud-topbar { width: max-content; max-width: none; }
    #t3-hud-topbar.is-tight .t3-hud-metric { padding: 0 3px; }
    #t3-hud-topbar.is-tight .t3-hud-sub-badge,
    #t3-hud-topbar.is-mini :is(.lbl, #t3-hud-speed-label) { display: none; }
    #t3-hud-topbar.is-mini { gap: 1px; padding: 0 4px; }
    #t3-hud-topbar.is-mini .t3-hud-metric { gap: 2px; padding: 0 2px; }
    #t3-hud-topbar.is-mini .t3-hud-sep { margin: 0; }
    #t3-hud-topbar .is-overflow-hidden, #t3-hud-quota-rings .is-overflow-hidden { display: none; }

    /* Subagent split-pane capsule & independent plan dock/board */
    #t3-hud-sub-bar {
      box-sizing: border-box;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      display: inline-flex;
      align-items: center;
      gap: 2px;
      height: 27px;
      padding: 0 7px;
      border-radius: 8px;
      background: var(--hud-bg-solid);
      border: 1px solid var(--hud-border);
      box-shadow: 0 1px 3px #00000005;
      font-size: 10px;
      line-height: 1;
      user-select: none;
      width: max-content;
      max-width: none;
      transition: opacity 0.15s ease;
      z-index: 42;
    }
    #t3-hud-sub-bar.is-hidden {
      display: none !important;
    }
    #t3-hud-sub-bar.is-tight .t3-hud-metric {
      padding: 0 3px;
    }
    #t3-hud-sub-bar.is-mini {
      gap: 1px;
      padding: 0 4px;
    }
    #t3-hud-sub-bar.is-mini .t3-hud-metric {
      gap: 2px;
      padding: 0 2px;
    }
    #t3-hud-sub-bar.is-mini .lbl {
      display: none;
    }
    #t3-hud-sub-bar.is-mini .t3-hud-sep {
      margin: 0;
    }
    #t3-hud-sub-bar .is-overflow-hidden {
      display: none;
    }

    #t3-hud-sub-plan-dock {
      box-sizing: border-box;
      position: fixed;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      pointer-events: none;
      z-index: 43;
      -webkit-app-region: no-drag;
    }
    #t3-hud-sub-plan-dock[hidden],
    #t3-hud-sub-plan-handle[hidden],
    #t3-hud-sub-plan-board[hidden] {
      display: none !important;
    }
    #t3-hud-sub-plan-handle {
      box-sizing: border-box;
      position: relative;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      gap: 5px;
      height: 24px;
      padding: 0 10px;
      border: 1px solid var(--hud-border);
      border-radius: 999px;
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      box-shadow: 0 1px 3px rgba(0, 0, 0, 0.07);
      font: 500 11.5px/1 -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      white-space: nowrap;
      cursor: pointer;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      transition: background-color 0.15s, border-color 0.15s;
    }
    #t3-hud-root[data-theme="dark"] #t3-hud-sub-plan-handle {
      box-shadow: 0 1px 4px rgba(0, 0, 0, 0.4);
    }
    #t3-hud-sub-plan-handle:hover,
    #t3-hud-sub-plan-handle:focus-visible {
      background: var(--hud-surface);
      outline: 1.5px solid var(--hud-fg);
      outline-offset: 1px;
    }
    .t3-sub-plan-indicator {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      white-space: nowrap;
      line-height: 1;
    }
    .t3-sub-plan-icon {
      display: inline-flex;
      align-items: center;
      color: var(--hud-muted);
      flex: none;
    }
    .t3-sub-plan-status {
      color: var(--hud-fg);
      font-weight: 500;
    }
    .t3-sub-plan-count {
      color: var(--hud-muted);
      font-variant-numeric: tabular-nums;
      font-weight: 500;
    }
    #t3-hud-sub-plan-board {
      box-sizing: border-box;
      position: fixed;
      z-index: 62;
      display: block;
      min-height: 0;
      padding: 0;
      max-width: calc(100vw - 16px);
      overflow: auto;
      overscroll-behavior: contain;
      pointer-events: auto;
      border: 1px solid var(--hud-border);
      border-radius: 12px;
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      box-shadow: var(--hud-shadow);
      font-size: 12px;
      line-height: 1.55;
      -webkit-app-region: no-drag;
    }
    .t3-sub-plan-popover {
      padding: 13px 15px;
    }
    .t3-sub-plan-summary {
      display: flex;
      align-items: baseline;
      justify-content: space-between;
      gap: 8px;
      margin-bottom: 10px;
      padding-bottom: 8px;
      border-bottom: 1px solid var(--hud-border);
      color: var(--hud-muted);
      font-size: 11px;
    }
    .t3-sub-plan-summary strong {
      color: var(--hud-fg);
      font-size: 12px;
      font-weight: 600;
      letter-spacing: -0.01em;
      font-variant-numeric: tabular-nums;
    }
    .t3-sub-plan-steps {
      display: flex;
      flex-direction: column;
      gap: 8px;
      margin: 0;
      padding: 0;
      list-style: none;
    }
    .t3-sub-plan-step {
      display: flex;
      gap: 9px;
      align-items: flex-start;
      min-width: 0;
      font-size: 11.5px;
      line-height: 1.55;
      color: var(--hud-fg);
    }
    .t3-sub-plan-step-icon {
      display: grid;
      place-items: center;
      flex: none;
      width: 16px;
      height: 16px;
      margin-top: 2px;
      border: 1.5px solid var(--hud-border);
      border-radius: 50%;
      font-size: 9.5px;
      font-weight: 700;
      line-height: 1;
      color: var(--hud-muted);
    }
    .t3-sub-plan-step-text {
      min-width: 0;
      overflow-wrap: anywhere;
    }
    .t3-sub-plan-step.is-completed {
      color: var(--hud-muted);
    }
    .t3-sub-plan-step.is-completed .t3-sub-plan-step-icon {
      background: var(--hud-fg);
      border-color: var(--hud-fg);
      color: var(--hud-bg-solid);
    }
    .t3-sub-plan-step.is-completed .t3-sub-plan-step-text {
      text-decoration: line-through;
    }
    .t3-sub-plan-step.is-in-progress {
      font-weight: 580;
      color: var(--hud-fg);
    }
    .t3-sub-plan-step.is-in-progress .t3-sub-plan-step-icon {
      border-color: var(--hud-fg);
      color: var(--hud-fg);
      background: var(--hud-surface);
    }
    .t3-sub-plan-doc {
      max-height: 280px;
      overflow: auto;
      white-space: pre-wrap;
      overflow-wrap: anywhere;
      color: var(--hud-muted);
      font-size: 11px;
    }
    @media(max-width:639px){#t3-hud-popover{max-height:calc(100dvh - 120px);overflow:auto}}
    @media(prefers-reduced-motion:reduce){#t3-hud-root *,#t3-hud-root *:before,#t3-hud-root *:after{animation:none!important;transition:none!important}}

`;
