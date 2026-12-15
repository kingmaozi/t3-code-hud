export const HUD_CSS_POPOVERS = `
    .t3-git-hdr {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      flex: none;
      height: 44px;
      padding: 0 14px;
      border-bottom: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-surface) 45%, var(--hud-bg-solid));
      cursor: grab;
      user-select: none;
      touch-action: none;
    }
    .t3-git-hdr:active {
      cursor: grabbing;
    }
    .t3-git-hdr-left {
      display: flex;
      align-items: center;
      gap: 7px;
      min-width: 0;
      flex: 1;
    }
    .t3-git-repo {
      font-weight: 600;
      font-size: 13px;
      flex: none;
      white-space: nowrap;
    }
    .t3-git-symbol {
      display: block;
      flex: none;
    }
    .t3-git-repo-state {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
      max-width: 240px;
      padding: 3px 7px;
      border: 1px solid var(--hud-border);
      border-radius: 6px;
      background: var(--hud-bg-solid);
      color: var(--hud-muted);
      font-size: 10.5px;
    }
    .t3-git-branch-pill {
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-git-hdr-actions {
      display: flex;
      align-items: center;
      gap: 4px;
      flex: none;
    }
    .t3-git-icon-btn {
      border: 1px solid transparent;
      background: transparent;
      color: var(--hud-muted);
      width: 26px;
      height: 26px;
      padding: 0;
      border-radius: 6px;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      cursor: pointer;
      transition: background 0.12s, color 0.12s;
    }
    .t3-git-icon-btn:hover {
      background: var(--hud-hover);
      color: var(--hud-fg);
    }

    .t3-git-search {
      flex: 1 1 150px;
      min-width: 0;
      max-width: 210px;
      height: 26px;
      margin-left: auto;
      padding: 0 8px;
      border-radius: 6px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      font: inherit;
      font-size: 11.5px;
      outline: none;
    }
    .t3-git-search:focus {
      border-color: #5d5d5d;
    }
    #t3-hud-git-drawer button:focus-visible,
    .t3-git-row:focus-visible {
      outline: 2px solid #5d5d5d;
      outline-offset: -2px;
    }
    .t3-git-status-badge {
      flex: none;
      padding-left: 6px;
      border-left: 1px solid var(--hud-border);
      white-space: nowrap;
      font-variant-numeric: tabular-nums;
    }

    .t3-git-branch-diff-bar {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 10px;
      flex: none;
      padding: 6px 14px;
      border-bottom: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-surface) 30%, var(--hud-bg-solid));
      min-width: 0;
    }
    .t3-git-branch-diff-bar.hidden {
      display: none;
    }
    .t3-git-branch-diff-pill {
      display: inline-flex;
      align-items: center;
      gap: 7px;
      min-width: 0;
      max-width: calc(100% - 84px);
      height: 26px;
      padding: 0 10px;
      border-radius: 999px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      font: inherit;
      font-size: 11.5px;
      font-variant-numeric: tabular-nums;
      cursor: pointer;
      transition: background 0.12s ease, border-color 0.12s ease, box-shadow 0.12s ease;
    }
    .t3-git-branch-diff-pill:hover {
      background: var(--hud-hover);
      border-color: color-mix(in srgb, var(--hud-fg) 28%, var(--hud-border));
    }
    .t3-git-branch-diff-pill.active {
      border-color: var(--hud-fg);
      background: var(--hud-hover);
      box-shadow: 0 0 0 1px color-mix(in srgb, var(--hud-fg) 14%, transparent);
    }
    .t3-git-branch-diff-sym {
      flex: none;
      font-weight: 600;
      color: var(--hud-muted);
    }
    .t3-git-branch-diff-label {
      flex: none;
      font-weight: 600;
      color: var(--hud-fg);
      white-space: nowrap;
    }
    .t3-git-branch-diff-base {
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      color: var(--hud-muted);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11px;
    }
    .t3-git-branch-diff-nums {
      flex: none;
      display: inline-flex;
      align-items: center;
      gap: 6px;
      margin-left: 2px;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11.5px;
      font-weight: 600;
      white-space: nowrap;
    }
    .t3-git-branch-diff-hint {
      flex: none;
      font-size: 11px;
      color: var(--hud-muted);
      white-space: nowrap;
      user-select: none;
    }

    #t3-git-stat-popover {
      box-sizing: border-box;
      position: fixed;
      z-index: 2147483002;
      pointer-events: none;
      min-width: 196px;
      max-width: 280px;
      padding: 10px 14px;
      border-radius: 12px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      box-shadow: var(--hud-shadow);
      color: var(--hud-fg);
      font-size: 12px;
      line-height: 1.45;
      font-variant-numeric: tabular-nums;
      opacity: 0;
      visibility: hidden;
      transform: translateY(2px);
      transition: opacity 0.1s ease, transform 0.1s ease;
    }
    #t3-git-stat-popover.visible {
      opacity: 1;
      visibility: visible;
      transform: translateY(0);
    }
    .t3-git-stat-pop-grid {
      display: grid;
      grid-template-columns: minmax(48px, 1fr) auto auto;
      align-items: baseline;
      gap: 4px 14px;
    }
    .t3-git-stat-pop-lbl {
      color: var(--hud-muted);
      font-size: 12px;
      white-space: nowrap;
    }
    .t3-git-stat-pop-num {
      text-align: right;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 12px;
      font-weight: 500;
      white-space: nowrap;
    }
    .t3-git-stat-pop-sep {
      grid-column: 1 / -1;
      height: 1px;
      background: var(--hud-border);
      margin: 4px 0;
    }
    .t3-git-stat-pop-total-lbl {
      color: var(--hud-fg);
      font-weight: 600;
      font-size: 12px;
      white-space: nowrap;
    }
    .t3-git-stat-pop-total-num {
      font-weight: 600;
    }

    .t3-git-list {
      flex: 1 1 0;
      min-height: 0;
      overflow-y: auto;
      overflow-x: hidden;
    }
    .t3-git-table-head,
    .t3-git-row {
      display: grid;
      grid-template-columns: var(--git-columns);
      align-items: stretch;
    }
    .t3-git-table-head {
      height: 34px;
      position: sticky;
      top: 0;
      z-index: 2;
      background: color-mix(in srgb, var(--hud-surface) 70%, var(--hud-bg-solid));
      box-shadow: 0 1px 0 var(--hud-border);
      color: var(--hud-muted);
      font-size: 12px;
      font-weight: 500;
    }
    .t3-git-table-head > div {
      display: flex;
      align-items: center;
      min-width: 0;
      padding: 0 12px;
      font-family: inherit;
      font-size: 12px;
    }
    .t3-git-table-head > div + div {
      border-left: 1px solid var(--hud-border);
    }
    .t3-git-table-head > div:nth-child(2) {
      border-left: 0;
    }
    .t3-git-table-head > div::before { display: none; }
    .t3-git-row {
      height: 38px;
      cursor: pointer;
      font-variant-numeric: tabular-nums;
      transition: background 0.1s ease;
    }
    .t3-git-row > div:not(.t3-git-graph-cell) {
      border-bottom: 1px solid color-mix(in srgb, var(--hud-border) 55%, transparent);
    }
    .t3-git-row:hover {
      background: var(--hud-hover);
    }
    .t3-git-row.selected {
      background: var(--hud-hover);
    }
    .t3-git-graph-cell,
    .t3-git-table-head > div:first-child {
      background: var(--git-lane-bg);
      border-right: 1px solid var(--hud-border);
    }
    .t3-git-graph-cell {
      display: flex;
      align-items: center;
      overflow: hidden;
    }
    .t3-git-main-cell {
      min-width: 0;
      display: flex;
      align-items: center;
      gap: 7px;
      padding: 0 12px;
      font-size: 13px;
    }
    .t3-git-refs {
      display: flex;
      align-items: center;
      gap: 4px;
      flex: 0 1 auto;
      min-width: 0;
      max-width: 78%;
    }
    .t3-git-ref {
      display: inline-flex;
      align-items: center;
      gap: 4px;
      min-width: 0;
      max-width: 155px;
      height: 21px;
      padding: 0 5px;
      border-radius: 6px;
      border: 1px solid var(--hud-border);
      background: var(--hud-surface);
      color: var(--hud-muted);
      font-size: 11px;
      font-weight: 400;
      white-space: nowrap;
      flex: 0 1 auto;
      overflow: hidden;
    }
    .t3-git-ref svg {
      flex: none;
    }
    .t3-git-ref.short {
      flex-shrink: 0;
    }
    .t3-git-ref-label {
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .t3-git-ref.head {
      flex: none;
      background: rgba(0, 0, 0, 0.04);
      border-color: rgba(0, 0, 0, 0.12);
      color: #5d5d5d;
      font-weight: 600;
    }
    html.dark .t3-git-ref.head {
      color: #5d5d5d;
    }

    .t3-git-subj {
      flex: 1;
      min-width: 0;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
      color: var(--hud-fg);
    }
    .t3-git-row-stat {
      flex: none;
      margin-left: auto;
      display: inline-flex;
      align-items: center;
      gap: 5px;
      padding: 1px 6px;
      border-radius: 999px;
      border: 1px solid transparent;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11px;
      font-weight: 500;
      font-variant-numeric: tabular-nums;
      white-space: nowrap;
      transition: background 0.1s ease, border-color 0.1s ease;
    }
    .t3-git-row-stat:hover {
      background: var(--hud-bg-solid);
      border-color: var(--hud-border);
    }
    .t3-git-date,
    .t3-git-author,
    .t3-git-sha {
      position: relative;
      display: flex;
      align-items: center;
      min-width: 0;
      padding: 0 12px;
      color: var(--hud-muted);
      font-size: 12.5px;
    }
    .t3-git-date::before,
    .t3-git-author::before,
    .t3-git-sha::before {
      content: "";
      position: absolute;
      left: 0;
      top: 10px;
      bottom: 10px;
      width: 1px;
      background: var(--hud-border);
    }
    .t3-git-cell-text {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-git-sha {
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 12px;
    }

    /* Commit detail split pane inside drawer */
    #t3-hud-commit-pane {
      border-top: 1px solid var(--hud-border);
      background: var(--hud-surface);
      flex: 0 0 48%;
      min-height: 0;
      max-height: 48%;
      display: flex;
      flex-direction: column;
      overflow: hidden;
    }
    #t3-hud-commit-pane.hidden {
      display: none;
    }
    .t3-commit-hdr {
      display: flex;
      justify-content: space-between;
      align-items: flex-start;
      gap: 8px;
      padding: 8px 12px 6px;
      border-bottom: 1px solid var(--hud-border);
      font-size: 11.5px;
      flex: none;
    }
    .t3-commit-msg {
      font-weight: 600;
      white-space: pre-wrap;
      word-break: break-word;
      max-height: 54px;
      overflow-y: auto;
    }
    #t3-commit-meta {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-commit-body {
      flex: 1;
      min-height: 0;
      overflow: auto;
      padding: 8px 12px 12px;
      font-size: 11px;
    }
    .t3-commit-summary-card {
      display: flex;
      flex-direction: column;
      gap: 7px;
      padding: 10px 12px;
      margin-bottom: 10px;
      border-radius: 12px;
      border: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-bg-solid) 78%, transparent);
      backdrop-filter: blur(18px) saturate(155%);
      -webkit-backdrop-filter: blur(18px) saturate(155%);
      box-shadow: inset 0 1px 0 var(--hud-glass-top, rgba(255, 255, 255, 0.65)), 0 4px 16px rgba(0, 0, 0, 0.05);
      font-variant-numeric: tabular-nums;
      transition: transform 0.24s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.22s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.24s cubic-bezier(0.22, 1, 0.36, 1);
      animation: t3HudGlassBreath 3.2s ease-in-out infinite;
    }
    .t3-commit-summary-card:hover {
      transform: translateY(-1px);
      border-color: color-mix(in srgb, var(--hud-fg) 20%, var(--hud-border));
    }
    .t3-commit-summary-row {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      gap: 8px 16px;
      font-size: 11.5px;
    }
    .t3-commit-summary-item {
      display: inline-flex;
      align-items: baseline;
      gap: 6px;
      white-space: nowrap;
    }
    .t3-commit-summary-lbl {
      color: var(--hud-muted);
      font-weight: 500;
    }
    .t3-commit-summary-item.is-total .t3-commit-summary-lbl {
      color: var(--hud-fg);
      font-weight: 600;
    }
    .t3-commit-summary-nums {
      display: inline-flex;
      align-items: baseline;
      gap: 5px;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11.5px;
      font-weight: 600;
    }
    .t3-commit-ratio-wrap {
      display: flex;
      align-items: center;
      gap: 8px;
    }
    .t3-commit-ratio-bar {
      flex: 1;
      height: 4px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 10%, transparent);
      overflow: hidden;
      display: flex;
    }
    .t3-commit-ratio-code {
      height: 100%;
      background: var(--hud-fg);
      transition: width 0.2s ease;
    }
    .t3-commit-ratio-test {
      height: 100%;
      background: color-mix(in srgb, var(--hud-fg) 30%, transparent);
      transition: width 0.2s ease;
    }
    .t3-commit-ratio-meta {
      flex: none;
      font-size: 10px;
      color: var(--hud-muted);
      white-space: nowrap;
    }
    .t3-insights-panel {
      padding: 8px 10px;
      margin-bottom: 8px;
      border-radius: 8px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
    }
    .t3-insights-hdr {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      margin-bottom: 6px;
    }
    .t3-insights-title {
      font-size: 11.5px;
      font-weight: 600;
      color: var(--hud-fg);
    }
    .t3-insights-count {
      font-size: 10.5px;
      color: var(--hud-muted);
      font-variant-numeric: tabular-nums;
    }
    .t3-insights-clean {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      font-size: 11px;
      font-weight: 500;
      color: #059669;
    }
    html.dark .t3-insights-clean,
    #t3-hud-root[data-theme="dark"] .t3-insights-clean {
      color: #34d399;
    }
    .t3-insight-unavailable {
      font-size: 11px;
      line-height: 1.45;
      color: #b45309;
      background: rgba(217, 119, 6, 0.08);
      border: 1px solid rgba(217, 119, 6, 0.24);
      border-radius: 6px;
      padding: 5px 8px;
    }
    html.dark .t3-insight-unavailable,
    #t3-hud-root[data-theme="dark"] .t3-insight-unavailable {
      color: #fbbf24;
      background: rgba(251, 191, 36, 0.1);
      border-color: rgba(251, 191, 36, 0.26);
    }
    @media (prefers-reduced-motion: reduce) {
      .t3-commit-summary-card {
        animation: none;
        transition: none;
        transform: none;
      }
    }
`;
