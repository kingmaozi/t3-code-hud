#!/usr/bin/env bash
set -euo pipefail

guardian_label="com.t3hud.guardian"
guardian_target="gui/$(id -u)/$guardian_label"
if command -v launchctl >/dev/null 2>&1 && launchctl print "$guardian_target" >/dev/null 2>&1; then
  launchctl bootout "$guardian_target"
fi
rm -f "$HOME/Library/LaunchAgents/$guardian_label.plist"
rm -f "$HOME/.t3/bin/t3-hub" "$HOME/.t3/bin/t3-memory-setup" "$HOME/.t3/bin/memory-setup.mjs"
rm -rf "$HOME/.t3/hud-plugin"
rm -f "$HOME/.t3/bin/t3-hud" "$HOME/.t3/bin/t3-mcp-router" "$HOME/.t3/bin/pc-lite.mjs" "$HOME/.t3/bin/memory-stop-hook.mjs" "$HOME/.t3/bin/subagent-route-guard.mjs" "/opt/homebrew/bin/t3-hud" "/usr/local/bin/t3-hud" "$HOME/.local/bin/t3-hud"
rm -rf "$HOME/Applications/T3 Code HUD.app"
# Legacy /tmp locations (pre-hardening) — clean defensively; runtime now uses ~/.t3/hud-plugin/run/
rm -f "/tmp/t3-hud-active.pid" "/tmp/t3-hud-rpc.json" "/tmp/t3-hud-override-rpc.json"

echo "✅ T3 Code HUD 已完全卸载（原版 T3 Code.app 未做任何修改，重启即恢复原状）。"
