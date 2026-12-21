#!/usr/bin/env bash
set -euo pipefail

REPO_URL="https://github.com/kingmaozi/t3-code-hud.git"
SCRIPT_DIR=""
if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi

TMP_CLONE=""
TMP_RENDERER=""
TMP_LAUNCHER=""
DEST_DIR=""
STAGE_DIR=""
ROLLBACK_DIR=""
STAGE_COMMIT_ACTIVE=0
STAGE_COMMITTED_LIST=""
INSTALL_LOCK="$HOME/.t3/hud-install.lock"
INSTALL_LOCK_ACQUIRED=0
INSTALL_OWNER=""
rollback_staged_install() {
  if [[ "$STAGE_COMMIT_ACTIVE" == 1 && -n "$DEST_DIR" ]]; then
    if [[ -n "$STAGE_COMMITTED_LIST" && -f "$STAGE_COMMITTED_LIST" ]]; then
      local rel=""
      while IFS= read -r rel; do
        [[ -n "$rel" ]] || continue
        if [[ -n "$ROLLBACK_DIR" && ( -e "$ROLLBACK_DIR/$rel" || -L "$ROLLBACK_DIR/$rel" ) ]]; then
          mkdir -p "$(dirname "$DEST_DIR/$rel")" 2>/dev/null || true
          command mv -f "$ROLLBACK_DIR/$rel" "$DEST_DIR/$rel" 2>/dev/null || true
        else
          rm -rf -- "$DEST_DIR/$rel" 2>/dev/null || true
        fi
      done < "$STAGE_COMMITTED_LIST"
    fi
    if [[ -n "$ROLLBACK_DIR" && -d "$ROLLBACK_DIR" ]]; then
      local rb_file=""
      while IFS= read -r rb_file; do
        [[ -n "$rb_file" ]] || continue
        local rel_rb="${rb_file#"$ROLLBACK_DIR"/}"
        mkdir -p "$(dirname "$DEST_DIR/$rel_rb")" 2>/dev/null || true
        command mv -f "$rb_file" "$DEST_DIR/$rel_rb" 2>/dev/null || true
      done < <(find "$ROLLBACK_DIR" \( -type f -o -type l \) 2>/dev/null || true)
    fi
  fi
  if [[ -n "$STAGE_DIR" && -e "$STAGE_DIR" ]]; then
    rm -rf -- "$STAGE_DIR" 2>/dev/null || true
  fi
  if [[ -n "$ROLLBACK_DIR" && -e "$ROLLBACK_DIR" ]]; then
    rm -rf -- "$ROLLBACK_DIR" 2>/dev/null || true
  fi
}
cleanup() {
  rollback_staged_install
  local temp_dir
  for temp_dir in "$TMP_LAUNCHER" "$TMP_RENDERER" "$TMP_CLONE"; do
    if [[ -n "$temp_dir" ]]; then rm -rf -- "$temp_dir" || true; fi
  done
  if [[ "$INSTALL_LOCK_ACQUIRED" == 1 ]] &&
     { [[ -z "$INSTALL_OWNER" ]] || rm -- "$INSTALL_OWNER" 2>/dev/null; }; then
    rmdir "$INSTALL_LOCK" 2>/dev/null || true
  fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

is_live_pid() {
  kill -0 "$1" 2>/dev/null || ps -p "$1" -o pid= >/dev/null 2>&1
}

acquire_install_lock() {
  local owner deadline=$((SECONDS + 20))
  mkdir -p "$HOME/.t3"
  until mkdir -m 700 "$INSTALL_LOCK" 2>/dev/null; do
    if [[ -d "$INSTALL_LOCK" && ! -L "$INSTALL_LOCK" ]]; then
      for owner in "$INSTALL_LOCK"/owner-*; do
        # A failed unlink means another waiter already claimed that stale marker.
        if [[ -f "$owner" && ! -L "$owner" && "${owner##*/}" =~ ^owner-([1-9][0-9]*)\.[A-Za-z0-9]{6}$ ]] &&
           ! is_live_pid "${BASH_REMATCH[1]}" && rm -- "$owner" 2>/dev/null; then
          rmdir "$INSTALL_LOCK" 2>/dev/null || true
          break
        fi
      done
    fi
    if (( SECONDS >= deadline )); then
      echo "[t3-hud] Timed out waiting for the HUD install lock at $INSTALL_LOCK." >&2
      return 1
    fi
    sleep 0.25
  done
  INSTALL_LOCK_ACQUIRED=1
  INSTALL_OWNER="$(mktemp "$INSTALL_LOCK/owner-$$.XXXXXX")"
}

check_update_lock() {
  local owner
  if [[ -e "$RUN_DIR/hud-update-pending.json" || -L "$RUN_DIR/hud-update-pending.json" ]]; then
    echo "[t3-hud] An interrupted HUD update needs recovery. Run the update from the HUD before reinstalling." >&2
    return 1
  fi
  for owner in "$RUN_DIR/hud-update.lock"/owner-*; do
    if [[ -f "$owner" && "${owner##*/}" =~ ^owner-([1-9][0-9]*)-[a-f0-9-]{36}$ ]] &&
       is_live_pid "${BASH_REMATCH[1]}"; then
      echo "[t3-hud] A HUD update is running. Try installing again after it finishes." >&2
      return 1
    fi
  done
}

if [[ -z "$SCRIPT_DIR" || ! -d "$SCRIPT_DIR/src" ]]; then
  echo "[t3-hud] 正在拉取最新 t3-code-hud 仓库..."
  TMP_CLONE="$(mktemp -d)"
  git clone --depth 1 "$REPO_URL" "$TMP_CLONE"
  SCRIPT_DIR="$TMP_CLONE"
fi

hud_release_version="$(/usr/bin/plutil -extract version raw -o - "$SCRIPT_DIR/package.json")"
if [[ ! "$hud_release_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.+-]+)?$ ]]; then
  echo "[t3-hud] package.json 中的 HUD 版本无效。" >&2
  exit 1
fi

install_electron_run_as_node_disabled() {
  local app="$1"
  [[ -n "$app" ]] || return 1
  local fw="$app/Contents/Frameworks/Electron Framework.framework/Versions/A/Electron Framework"
  [[ -f "$fw" ]] || fw="$app/Contents/Frameworks/Electron Framework.framework/Electron Framework"
  [[ -f "$fw" ]] || return 1
  local probe_node="" cand
  for cand in /opt/homebrew/bin/node /usr/local/bin/node "$(command -v node 2>/dev/null || true)"; do
    if [[ -n "$cand" && -x "$cand" ]]; then probe_node="$cand"; break; fi
  done
  if [[ -n "$probe_node" ]]; then
    "$probe_node" -e '
      const fs = require("node:fs");
      const sentinel = Buffer.from("dL7pKGdnNz796PbbjQWNKmHXBZaB9tsX", "ascii");
      const fd = fs.openSync(process.argv[1], "r");
      try {
        const chunk = Buffer.allocUnsafe(4 * 1024 * 1024);
        let tail = Buffer.alloc(0);
        for (;;) {
          const n = fs.readSync(fd, chunk, 0, chunk.length, null);
          if (n <= 0) break;
          const view = tail.length ? Buffer.concat([tail, chunk.subarray(0, n)]) : chunk.subarray(0, n);
          const idx = view.indexOf(sentinel);
          if (idx >= 0) {
            const after = idx + sentinel.length;
            if (after + 3 <= view.length) {
              const b0 = view[after];
              const fuse0 = (b0 === 0x30 || b0 === 0x31) ? b0 : (b0 === 1 && view[after + 1] >= 1 ? view[after + 2] : 0x31);
              process.exit(fuse0 === 0x30 ? 0 : 1);
            }
          }
          const keep = Math.min(view.length, sentinel.length + 16);
          tail = Buffer.from(view.subarray(view.length - keep));
        }
      } finally { fs.closeSync(fd); }
      process.exit(1);
    ' "$fw" 2>/dev/null
    return $?
  fi
  if command -v python3 >/dev/null 2>&1; then
    python3 -c '
import sys
s = b"dL7pKGdnNz796PbbjQWNKmHXBZaB9tsX"
with open(sys.argv[1], "rb") as f:
    tail = b""
    while True:
        c = f.read(4 * 1024 * 1024)
        if not c: break
        v = tail + c
        i = v.find(s)
        if i >= 0 and i + len(s) + 3 <= len(v):
            a = v[i + len(s)]
            f0 = a if a in (48, 49) else (v[i + len(s) + 2] if a == 1 and v[i + len(s) + 1] >= 1 else 49)
            sys.exit(0 if f0 == 48 else 1)
        tail = v[-(len(s) + 16):]
sys.exit(1)
' "$fw" 2>/dev/null
    return $?
  fi
  return 1
}

install_node_has_capabilities() {
  local bin="$1"
  local use_run_as_node="$2"
  [[ -n "$bin" && -x "$bin" ]] || return 1
  if [[ "$use_run_as_node" == 1 ]]; then
    env -u NODE_OPTIONS ELECTRON_RUN_AS_NODE=1 "$bin" -e 'if (typeof fetch !== "function" || typeof WebSocket !== "function") process.exit(2);' >/dev/null 2>&1
  else
    env -u NODE_OPTIONS -u ELECTRON_RUN_AS_NODE "$bin" -e 'if (typeof fetch !== "function" || typeof WebSocket !== "function") process.exit(2);' >/dev/null 2>&1
  fi
}

JS_RUNNER=""
JS_RUNNER_USE_RUN_AS_NODE=0
if [[ -n "${T3_APP_PATH:-}" ]]; then
  t3_app_candidates=("$T3_APP_PATH")
else
  t3_app_candidates=(
    "/Applications/T3 Code (Beta).app"
    "/Applications/T3 Code.app"
    "/Applications/T3 Code (Nightly).app"
    "$HOME/Applications/T3 Code (Beta).app"
    "$HOME/Applications/T3 Code.app"
    "$HOME/Applications/T3 Code (Nightly).app"
  )
fi
for cand in "${t3_app_candidates[@]}"; do
  if [[ -n "$cand" && -d "$cand/Contents/MacOS" ]]; then
    if install_electron_run_as_node_disabled "$cand"; then
      continue
    fi
    T3_CAND_BIN="$(find "$cand/Contents/MacOS" -maxdepth 1 -type f -perm +111 | head -n 1)"
    if [[ -n "$T3_CAND_BIN" && -x "$T3_CAND_BIN" ]] && install_node_has_capabilities "$T3_CAND_BIN" 1; then
      JS_RUNNER="$T3_CAND_BIN"
      JS_RUNNER_USE_RUN_AS_NODE=1
      break
    fi
  fi
done
if [[ -z "$JS_RUNNER" ]]; then
  if [[ -n "${T3_HUD_NODE_BIN:-}" ]]; then
    node_candidates=("$T3_HUD_NODE_BIN")
  else
    node_candidates=("/opt/homebrew/bin/node" "/usr/local/bin/node" "$(command -v node 2>/dev/null || true)")
  fi
  for node_cand in "${node_candidates[@]}"; do
    if [[ -n "$node_cand" && -x "$node_cand" ]] && install_node_has_capabilities "$node_cand" 0; then
      JS_RUNNER="$node_cand"
      JS_RUNNER_USE_RUN_AS_NODE=0
      break
    fi
  done
fi
if [[ -z "$JS_RUNNER" ]]; then
  echo "[t3-hud] 未找到支持 fetch 与 WebSocket 的可用 Node 运行时。安装已中止。" >&2
  exit 1
fi

run_js_runner() {
  if [[ "$JS_RUNNER_USE_RUN_AS_NODE" == 1 ]]; then
    env -u NODE_OPTIONS ELECTRON_RUN_AS_NODE=1 "$JS_RUNNER" "$@"
  else
    env -u NODE_OPTIONS -u ELECTRON_RUN_AS_NODE "$JS_RUNNER" "$@"
  fi
}

DEST_DIR="$HOME/.t3/hud-plugin"
BIN_DIR="$HOME/.t3/bin"
RUN_DIR="$DEST_DIR/run"
CONFIG_FILE="$DEST_DIR/config.json"

if ! command -v python3 >/dev/null 2>&1; then
  echo "[t3-hud] python3 is required to install the native t3-hub binary safely." >&2
  exit 1
fi

check_or_install_rust_hub() {
  python3 -I - "$1" "$2" "$BIN_DIR" "$SCRIPT_DIR" "$hud_release_version" <<'T3_INSTALL_RUST_PY_EOF'
import hashlib
import json
import os
import secrets
import shutil
import stat
import subprocess
import sys
from contextlib import ExitStack


def reject_json_constant(value):
    raise ValueError(f"invalid JSON constant: {value}")


# Match the source/destination pairs in t3-daemon/src/assets.rs. Only open
# repository paths from this list, never paths supplied by the executable.
core_assets = {
    "src/renderer-ui.js": "renderer-base.js",
    "src/hub-drawer-ui.js": "hub-drawer-ui.js",
    "plugins/t3-hub-memory/ui.js": "plugins/t3-hub-memory/ui.js",
    "plugins/t3-hub-memory/plugin.json": "plugins/t3-hub-memory/plugin.json",
}
companion_assets = {
    "plugins/t3-hub-companion/ui.js": "plugins/t3-hub-companion/ui.js",
    "plugins/t3-hub-companion/plugin.json": "plugins/t3-hub-companion/plugin.json",
}
mode, source, bin_dir, repo, release = sys.argv[1:]


def verify_binary(executable):
    probe = subprocess.run(
        [executable, "version"], stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=5, check=True,
    )
    version = json.loads(probe.stdout.decode("utf-8"), parse_constant=reject_json_constant)
    if not isinstance(version, dict) or version.get("ok") is not True or version.get("binary") != "t3-hub":
        raise ValueError("version response did not identify t3-hub")
    capabilities = version.get("capabilities")
    if not isinstance(capabilities, dict) or any(
        capabilities.get(name) is not True for name in ("rustMemory", "rustDaemon", "embeddedAssets")
    ):
        raise ValueError("version response is missing required t3-hub capabilities")
    with open(os.path.join(repo, "package.json"), encoding="utf-8") as package:
        if json.load(package).get("version") != release or version.get("version") != release:
            raise ValueError(f"version mismatch: expected {release}, received {version.get('version')!r}")

    reported = version.get("assets")
    all_assets = {**core_assets, **companion_assets}
    if not isinstance(reported, list) or len(reported) not in (len(core_assets), len(all_assets)):
        raise ValueError("expected six embedded assets")
    assets = all_assets if len(reported) == len(all_assets) else core_assets
    for source_path, name in assets.items():
        file_path = os.path.join(repo, source_path)
        if not os.path.isfile(file_path):
            if source_path.startswith("plugins/"):
                plugin_dir = os.path.dirname(file_path)
                if not os.path.isdir(plugin_dir):
                    raise ValueError(f"Missing required official plugin directory: {plugin_dir}")
            raise ValueError(f"Missing required file: {file_path}")
        with open(file_path, "rb") as asset_file:
            content = asset_file.read()
        entry = next((a for a in reported if isinstance(a, dict) and a.get("sourcePath") == source_path), None)
        if (not entry or entry.get("name") != name or type(entry.get("bytes")) is not int
                or entry["bytes"] != len(content) or entry.get("sha256") != hashlib.sha256(content).hexdigest()):
            raise ValueError(f"embedded asset mismatch: {source_path}")


try:
    if mode == "preflight":
        verify_binary(os.path.abspath(source))
        sys.exit(0)

    with ExitStack() as resources:
        directory_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
        parent_fd = os.open(os.path.dirname(bin_dir), directory_flags)
        resources.callback(os.close, parent_fd)
        dir_fd = os.open(os.path.basename(bin_dir), directory_flags, dir_fd=parent_fd)
        resources.callback(os.close, dir_fd)

        with open(source, "rb") as source_file:
            tmp_name = ".t3-hub." + secrets.token_hex(8)
            stage_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
            staged_fd = os.open(tmp_name, stage_flags, 0o600, dir_fd=dir_fd)
            try:
                with os.fdopen(staged_fd, "wb") as staged_file:
                    shutil.copyfileobj(source_file, staged_file)
                    staged_file.flush()
                    os.fchmod(staged_fd, 0o755)
                    os.fsync(staged_fd)
                    staged_stat = os.fstat(staged_fd)

                # Resolve the executable relative to the same directory as the rename.
                os.fchdir(dir_fd)
                verify_binary("./" + tmp_name)

                try:
                    target_mode = os.stat("t3-hub", dir_fd=dir_fd, follow_symlinks=False).st_mode
                except FileNotFoundError:
                    pass
                else:
                    if stat.S_ISDIR(target_mode):
                        raise IsADirectoryError("native t3-hub destination is a directory")

                if not os.path.samestat(staged_stat, os.stat(tmp_name, dir_fd=dir_fd, follow_symlinks=False)):
                    raise ValueError("staged t3-hub changed during verification")
                os.rename(tmp_name, "t3-hub", src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
                tmp_name = None
            finally:
                if tmp_name is not None:
                    try:
                        os.unlink(tmp_name, dir_fd=dir_fd)
                    except FileNotFoundError:
                        pass
except (OSError, subprocess.SubprocessError, ValueError, RecursionError) as exc:
    if mode == "preflight":
        print(f"[t3-hud] Rejected native t3-hub at {source}: {exc}", file=sys.stderr)
        sys.exit(1)
    print(f"[t3-hud] Could not install the native t3-hub binary at {bin_dir}/t3-hub: {exc}", file=sys.stderr)
    sys.exit(1)
T3_INSTALL_RUST_PY_EOF
}

rust_build_guidance() {
  echo "[t3-hud] Build t3-hub for HUD $hud_release_version from this checkout: cargo build --release --manifest-path rust/Cargo.toml -p t3-cli --locked" >&2
  echo "[t3-hud] From the rust/ directory: cargo build --release --locked -p t3-cli" >&2
}

verify_rust_hub_binary() {
  local cand="$1"
  [[ -n "$cand" && -f "$cand" && -x "$cand" ]] || return 1
  check_or_install_rust_hub preflight "$cand"
}

RUST_BIN_SOURCE=""
if [[ -n "${T3_HUB_RUST_BIN:-}" ]]; then
  if verify_rust_hub_binary "$T3_HUB_RUST_BIN"; then
    RUST_BIN_SOURCE="$T3_HUB_RUST_BIN"
  else
    echo "[t3-hud] T3_HUB_RUST_BIN is missing, not executable, or failed capability check (rustMemory/rustDaemon), version or embedded asset verification: $T3_HUB_RUST_BIN" >&2
    rust_build_guidance
    exit 1
  fi
else
  for rust_cand in "$SCRIPT_DIR/rust/target/release/t3-hub" "$BIN_DIR/t3-hub"; do
    if verify_rust_hub_binary "$rust_cand"; then
      RUST_BIN_SOURCE="$rust_cand"
      break
    fi
  done
  if [[ -z "$RUST_BIN_SOURCE" ]]; then
    echo "[t3-hud] Missing or invalid native t3-hub binary (checked $SCRIPT_DIR/rust/target/release/t3-hub and $BIN_DIR/t3-hub)." >&2
    rust_build_guidance
    echo "[t3-hud] Or set T3_HUB_RUST_BIN=/path/to/t3-hub and re-run bash install.sh." >&2
    exit 1
  fi
fi
if [[ -L "$HOME/.t3" || -L "$BIN_DIR" ]]; then
  echo "[t3-hud] Refusing native t3-hub installation through a symbolic link at $HOME/.t3 or $BIN_DIR." >&2
  exit 1
fi
acquire_install_lock
check_update_lock
mkdir -p "$BIN_DIR"

if [[ -L "$DEST_DIR" ]]; then
  rm -f "$DEST_DIR"
fi
mkdir -p "$DEST_DIR"

STAGE_DIR="$DEST_DIR/.staging-$$"
ROLLBACK_DIR="$DEST_DIR/.rollback-$$"
rm -rf -- "$STAGE_DIR" "$ROLLBACK_DIR"
mkdir -p "$STAGE_DIR" "$ROLLBACK_DIR"
chmod 0700 "$STAGE_DIR" "$ROLLBACK_DIR" 2>/dev/null || true

STAGE_REL_LIST="$STAGE_DIR/.stage-files.list"
STAGE_COMMITTED_LIST="$STAGE_DIR/.committed-files.list"
: > "$STAGE_REL_LIST"
: > "$STAGE_COMMITTED_LIST"

stage_add_file() {
  local src_file="$1"
  local rel_path="$2"
  if [[ ! -f "$src_file" ]]; then
    echo "[t3-hud] Missing required file: $src_file" >&2
    return 1
  fi
  mkdir -p "$STAGE_DIR/$(dirname "$rel_path")"
  cp "$src_file" "$STAGE_DIR/$rel_path"
  printf '%s\n' "$rel_path" >> "$STAGE_REL_LIST"
}

# Stage all required core .cjs / .js / .py modules unconditionally (Rust single-track host)
CORE_SRC_MODULES=(
  bootstrap.cjs
  main-hook.cjs
  preload-bridge.cjs
  hud-cdp-host.cjs
  hub-bridge.cjs
  rust-daemon-bridge.cjs
  hud-runtime.cjs
  hud-config.cjs
  hud-health.cjs
  hud-release.cjs
  rust-memory-bridge.cjs
  renderer-ui.js
  hub-drawer-ui.js
  embed-server.py
)
for f in "${CORE_SRC_MODULES[@]}"; do
  stage_add_file "$SCRIPT_DIR/src/$f" "$f"
done

# Validate the same source that will be atomically installed, before commit.
python3 -m py_compile "$STAGE_DIR/embed-server.py" || {
  echo "[t3-hud] staged embed-server.py failed py_compile" >&2
  exit 1
}
chmod +x "$STAGE_DIR/embed-server.py"

# Stage official bundled plugins (plugins/t3-hub-memory/) — mandatory
if [[ ! -d "$SCRIPT_DIR/plugins/t3-hub-memory" ]]; then
  echo "[t3-hud] Missing required official plugin directory: $SCRIPT_DIR/plugins/t3-hub-memory" >&2
  exit 1
fi
for pf in plugin.json backend.cjs ui.js; do
  stage_add_file "$SCRIPT_DIR/plugins/t3-hub-memory/$pf" "plugins/t3-hub-memory/$pf"
done

# Stage official bundled plugins (plugins/t3-hub-companion/) — mandatory
if [[ ! -d "$SCRIPT_DIR/plugins/t3-hub-companion" ]]; then
  echo "[t3-hud] Missing required official plugin directory: $SCRIPT_DIR/plugins/t3-hub-companion" >&2
  exit 1
fi
for pf in plugin.json ui.js; do
  stage_add_file "$SCRIPT_DIR/plugins/t3-hub-companion/$pf" "plugins/t3-hub-companion/$pf"
done

# Validate syntax of every staged .cjs and .js file with node --check before touching DEST_DIR
while IFS= read -r rel_path; do
  [[ -n "$rel_path" ]] || continue
  case "$rel_path" in
    *.cjs|*.js)
      if ! run_js_runner --check "$STAGE_DIR/$rel_path"; then
        echo "[t3-hud] Syntax check failed for $rel_path" >&2
        exit 1
      fi
      ;;
  esac
done < "$STAGE_REL_LIST"

if [[ -L "$DEST_DIR/plugins" ]]; then rm -f "$DEST_DIR/plugins"; fi
if [[ -L "$DEST_DIR/plugins/t3-hub-memory" ]]; then rm -f "$DEST_DIR/plugins/t3-hub-memory"; fi
if [[ -L "$DEST_DIR/plugins/t3-hub-companion" ]]; then rm -f "$DEST_DIR/plugins/t3-hub-companion"; fi

# Atomic commit: back up existing files into $ROLLBACK_DIR, then mv -f from $STAGE_DIR
STAGE_COMMIT_ACTIVE=1
while IFS= read -r rel_path; do
  [[ -n "$rel_path" ]] || continue
  dst_file="$DEST_DIR/$rel_path"
  rb_file="$ROLLBACK_DIR/$rel_path"
  mkdir -p "$(dirname "$dst_file")"
  if [[ -e "$dst_file" || -L "$dst_file" ]]; then
    mkdir -p "$(dirname "$rb_file")"
    mv -f "$dst_file" "$rb_file"
  fi
  mv -f "$STAGE_DIR/$rel_path" "$dst_file"
  printf '%s\n' "$rel_path" >> "$STAGE_COMMITTED_LIST"
done < "$STAGE_REL_LIST"

# Commit complete: disarm rollback and remove temporary staging + rollback directories
STAGE_COMMIT_ACTIVE=0
rm -rf -- "$STAGE_DIR" "$ROLLBACK_DIR"
STAGE_DIR=""
ROLLBACK_DIR=""
STAGE_COMMITTED_LIST=""

# T3_EMBED_LAUNCHD_UPGRADE_START
LAUNCHD_PLIST="$HOME/Library/LaunchAgents/com.t3tools.powercontext-embed.plist"
# Preserve an explicit zero-memory choice across upgrades. This block does not
# bootstrap/kickstart launchd: installation alone must not start a stopped job.
if command -v python3 >/dev/null 2>&1; then
  if ! python3 - "$LAUNCHD_PLIST" "$HOME/.t3/hub/embed-config.json" "$DEST_DIR/embed-server.py" <<'T3_EMBED_PLIST_PY_EOF'
import json
import os
import pathlib
import plistlib
import sys
import tempfile

plist_path, config_path, server_path = map(pathlib.Path, sys.argv[1:])
# The launchd label predates HUD and can belong to a standalone PowerContext.
# Only upgrade an existing regular plist that already runs HUD's own server.
if plist_path.is_symlink() or not plist_path.is_file():
    sys.exit(0)
try:
    previous = plist_path.read_bytes()
    plist = plistlib.loads(previous)
except (OSError, ValueError, plistlib.InvalidFileException):
    sys.exit(0)
if not isinstance(plist, dict) or plist.get("Label") != "com.t3tools.powercontext-embed":
    sys.exit(0)
args = plist.get("ProgramArguments", [])
if not isinstance(args, list) or len(args) < 2 or args[1] != str(server_path):
    sys.exit(0)
try:
    config = json.loads(config_path.read_text())
except FileNotFoundError:
    config = {}
except (OSError, ValueError):
    sys.exit(0)
if not isinstance(config, dict):
    sys.exit(0)
fts_ids = ("fts5", "fts5-only", "fts5-zero-ram")
zero_memory = config.get("mode") in fts_ids or config.get("modelId") in fts_ids
keep_alive = not zero_memory and plist.get("KeepAlive") is not False
plist["KeepAlive"] = keep_alive
# RunAtLoad would also wake an explicitly stopped zero-memory job on login.
if not keep_alive:
    plist["RunAtLoad"] = False
env = plist.setdefault("EnvironmentVariables", {})
if not isinstance(env, dict):
    sys.exit(0)
env["HF_HUB_DISABLE_XET"] = "1"
if config.get("mode") == "mlx" and isinstance(config.get("modelId"), str) and config["modelId"]:
    env["EMBED_MODEL"] = config["modelId"]
    env["EMBED_NAME"] = config["modelId"].rsplit("/", 1)[-1]
data = plistlib.dumps(plist)
if data != previous:
    fd, name = tempfile.mkstemp(dir=plist_path.parent, prefix=".t3-hud-embed-")
    temporary = pathlib.Path(name)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
        if not plist_path.is_symlink() and plist_path.read_bytes() == previous:
            temporary.replace(plist_path)
    finally:
        temporary.unlink(missing_ok=True)
T3_EMBED_PLIST_PY_EOF
  then
    echo "[t3-hud] Existing Hub embedding job setup skipped. HUD installation will continue." >&2
  fi
fi
# T3_EMBED_LAUNCHD_UPGRADE_END

# Remove symlink hijack at BIN_DIR before copy: previous installs may have
# left ~/.t3/bin/t3-hud as a symlink to ~/.t3/userdata/attachments/... .
# cp to a symlink would follow it and update the stale userdata copy, leaving
# BIN_DIR as an indirection instead of the canonical regular file.
if [[ -L "$BIN_DIR/t3-hud" ]]; then
  rm -f "$BIN_DIR/t3-hud"
fi
cp "$SCRIPT_DIR/bin/t3-hud" "$BIN_DIR/t3-hud"
chmod +x "$BIN_DIR/t3-hud"
if [[ -f "$SCRIPT_DIR/bin/t3-mcp-router" ]]; then cp "$SCRIPT_DIR/bin/t3-mcp-router" "$BIN_DIR/t3-mcp-router"; chmod +x "$BIN_DIR/t3-mcp-router"; fi
if [[ -f "$SCRIPT_DIR/bin/t3-memory-setup" ]]; then
  if [[ -L "$BIN_DIR/t3-memory-setup" ]]; then
    echo "[t3-hud] 保留已有的 t3-memory-setup 链接，请在 Hub 中完成记忆接入。" >&2
  else
    cp "$SCRIPT_DIR/bin/t3-memory-setup" "$BIN_DIR/t3-memory-setup"
    chmod +x "$BIN_DIR/t3-memory-setup"
  fi
fi
for hs in pc-lite.mjs memory-setup.mjs memory-stop-hook.mjs subagent-route-guard.mjs; do
  if [[ -f "$SCRIPT_DIR/scripts/$hs" ]]; then
    mkdir -p "$BIN_DIR" "$HOME/.t3/hub/bin" "$DEST_DIR/scripts" 2>/dev/null || true
    # A standalone PowerContext may own the shared pc-lite command.
    if [[ "$hs" != pc-lite.mjs ]] || { [[ ! -L "$BIN_DIR/$hs" ]] &&
       { [[ ! -e "$BIN_DIR/$hs" ]] || cmp -s "$BIN_DIR/$hs" "$DEST_DIR/scripts/$hs"; }; }; then
      cp "$SCRIPT_DIR/scripts/$hs" "$BIN_DIR/$hs"
      chmod +x "$BIN_DIR/$hs"
    fi
    for hud_script_dir in "$HOME/.t3/hub/bin" "$DEST_DIR/scripts"; do
      if [[ ! -L "$hud_script_dir" && ! -L "$hud_script_dir/$hs" ]]; then
        cp "$SCRIPT_DIR/scripts/$hs" "$hud_script_dir/$hs"
        chmod +x "$hud_script_dir/$hs"
      fi
    done
  fi
done

# Keep the release stamp in independent metadata so a later raw base copy
# cannot erase it. Stage the complete bundle before exposing it to a live T3.
# Embedding the drawer keeps it in the same CSP-safe executeJavaScript payload.
TMP_RENDERER="$(mktemp -d "$DEST_DIR/.t3-hud-renderer.XXXXXX")"
cp "$SCRIPT_DIR/src/renderer-ui.js" "$TMP_RENDERER/renderer-base.js"
printf '{"version":"%s"}\n' "$hud_release_version" > "$TMP_RENDERER/hud-release.json"
run_js_runner -e '
    const fs = require("node:fs"), path = require("node:path");
    const [pluginDir, stageDir, version] = process.argv.slice(1);
    const { assembleRenderer } = require(path.resolve(pluginDir, "hud-release.cjs"));
    const base = fs.readFileSync(path.join(stageDir, "renderer-base.js"), "utf8");
    const drawer = fs.readFileSync(path.join(pluginDir, "hub-drawer-ui.js"), "utf8");
    process.stdout.write(assembleRenderer(base, drawer, { version }));
  ' "$DEST_DIR" "$TMP_RENDERER" "$hud_release_version" > "$TMP_RENDERER/renderer-ui.js"
chmod 0600 "$TMP_RENDERER/renderer-ui.js" "$TMP_RENDERER/renderer-base.js" "$TMP_RENDERER/hud-release.json"
for renderer_file in renderer-base.js hud-release.json renderer-ui.js; do
  mv -f "$TMP_RENDERER/$renderer_file" "$DEST_DIR/$renderer_file"
done

# Install only a new skill or the exact known legacy template; preserve custom
# instructions and symlinks. This does not start a host, model, or MCP process.
if [[ -f "$SCRIPT_DIR/scripts/install-memory-skill.cjs" ]]; then
  if ! run_js_runner "$SCRIPT_DIR/scripts/install-memory-skill.cjs"; then
    echo "[t3-hud] Memory skill setup skipped. HUD installation will continue." >&2
  fi
fi

if [[ -d "/opt/homebrew/bin" && -w "/opt/homebrew/bin" ]]; then
  ln -sf "$BIN_DIR/t3-hud" "/opt/homebrew/bin/t3-hud"
elif [[ -d "/usr/local/bin" && -w "/usr/local/bin" ]]; then
  ln -sf "$BIN_DIR/t3-hud" "/usr/local/bin/t3-hud"
else
  mkdir -p "$HOME/.local/bin"
  ln -sf "$BIN_DIR/t3-hud" "$HOME/.local/bin/t3-hud"
fi

# Create macOS Spotlight / Dock Launcher App ("~/Applications/T3 Code HUD.app")
APP_WRAPPER="$HOME/Applications/T3 Code HUD.app"
mkdir -p "$APP_WRAPPER/Contents/MacOS" "$APP_WRAPPER/Contents/Resources"

LAUNCHER_BIN="$APP_WRAPPER/Contents/MacOS/T3 Code HUD"
if command -v clang >/dev/null 2>&1; then
  TMP_LAUNCHER="$(mktemp -d "${TMPDIR:-/tmp}/t3-hud-launcher.XXXXXX")"
  LAUNCHER_SRC="$TMP_LAUNCHER/launcher.c"
  cat > "$LAUNCHER_SRC" <<'EOF'
#include <unistd.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
int main(void) {
  const char *home = getenv("HOME");
  if (!home || !home[0]) home = "/Users";
  char bin[4096];
  snprintf(bin, sizeof(bin), "%s/.t3/bin/t3-hud", home);
  char *args[] = { "t3-hud", "start", (char *)0 };
  execv(bin, args);
  return 1;
}
EOF
  if TMPDIR="$TMP_LAUNCHER" clang -arch arm64 -arch x86_64 -O2 -o "$LAUNCHER_BIN" "$LAUNCHER_SRC" >/dev/null 2>&1; then
    : # universal Mach-O launcher ready
  elif TMPDIR="$TMP_LAUNCHER" clang -O2 -o "$LAUNCHER_BIN" "$LAUNCHER_SRC" >/dev/null 2>&1; then
    : # single-arch fallback ready
  else
    cat > "$LAUNCHER_BIN" <<'EOF2'
#!/usr/bin/env bash
exec "$HOME/.t3/bin/t3-hud" start
EOF2
  fi
else
  cat > "$LAUNCHER_BIN" <<'EOF'
#!/usr/bin/env bash
exec "$HOME/.t3/bin/t3-hud" start
EOF
fi
chmod +x "$LAUNCHER_BIN"
cat > "$APP_WRAPPER/Contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>T3 Code HUD</string>
  <key>CFBundleIdentifier</key>
  <string>com.kingmaozi.t3code.hud</string>
  <key>CFBundleName</key>
  <string>T3 Code HUD</string>
  <key>CFBundleDisplayName</key>
  <string>T3 Code HUD</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>1.0.0</string>
  <key>LSUIElement</key>
  <true/>
</dict>
</plist>
EOF

for candidate in "/Applications/T3 Code (Beta).app" "/Applications/T3 Code.app" "$HOME/Applications/T3 Code (Beta).app" "$HOME/Applications/T3 Code.app"; do
  if [[ -f "$candidate/Contents/Resources/icon.icns" ]]; then
    cp "$candidate/Contents/Resources/icon.icns" "$APP_WRAPPER/Contents/Resources/icon.icns" 2>/dev/null || true
    break
  fi
done

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_WRAPPER" >/dev/null 2>&1 || true
fi

# ---------------------------------------------------------------------------
# Language detection: --lang en|zh | T3_HUD_LANG | auto-detect system locale
# ---------------------------------------------------------------------------
INSTALL_LANG=""
LANG_ARG=""
for arg in "$@"; do
  case "$arg" in
    --lang)
      # next arg is the value (handled below)
      ;;
    --lang=*) LANG_ARG="${arg#--lang=}" ;;
  esac
done
# Capture --lang <val> form
prev=""
for arg in "$@"; do
  if [[ "$prev" == "--lang" ]]; then
    LANG_ARG="$arg"
  fi
  prev="$arg"
done
if [[ -n "${T3_HUD_LANG:-}" && -z "$LANG_ARG" ]]; then
  LANG_ARG="$T3_HUD_LANG"
fi

detect_locale_lang() {
  local lc=""
  for v in "${LC_ALL:-}" "${LC_MESSAGES:-}" "${LANG:-}"; do
    if [[ -n "$v" ]]; then lc="$v"; break; fi
  done
  # macOS primary language: AppleLanguages prints multiline plist, e.g.
  #   (
  #       "zh-Hans-CN",
  #       "en-CN"
  #   )
  # Strip punctuation to extract the first language token.
  local apple_lang=""
  if command -v defaults >/dev/null 2>&1; then
    apple_lang="$(defaults read -g AppleLanguages 2>/dev/null | tr -d '()", \t' | grep -v '^$' | head -n 1 || true)"
  fi
  # Explicit locale wins, but a Chinese Mac reports LANG=en_US.UTF-8 in
  # Terminal, so AppleLanguages is checked before generic en LANG.
  if [[ "$lc" == zh* ]]; then
    echo "zh"
    return 0
  fi
  if [[ "$lc" == en* && "$apple_lang" != zh* ]]; then
    echo "en"
    return 0
  fi
  if [[ "$apple_lang" == zh* ]]; then
    echo "zh"
    return 0
  fi
  if [[ "$apple_lang" == en* ]]; then
    echo "en"
    return 0
  fi
  # If nothing conclusive, default zh
  echo "zh"
}

if [[ -n "$LANG_ARG" ]]; then
  if [[ "$LANG_ARG" == "zh" || "$LANG_ARG" == "en" ]]; then
    INSTALL_LANG="$LANG_ARG"
  else
    INSTALL_LANG="zh"
  fi
else
  INSTALL_LANG="$(detect_locale_lang)"
fi

mkdir -p "$DEST_DIR"
if [[ -n "$JS_RUNNER" && -x "$JS_RUNNER" ]]; then
  T3_HUB_RUST_BIN="$RUST_BIN_SOURCE" run_js_runner -e '
    const path = require("node:path");
    const [cfgFile, defLang, explicitLang] = process.argv.slice(1);
    const { updateHudConfig, updateHudLanguage } = require(path.resolve(path.dirname(cfgFile), "hud-config.cjs"));
    const patch = { defaultLang: defLang };
    if (explicitLang === "zh" || explicitLang === "en") {
      patch.userLang = explicitLang;
      patch.langUpdatedAt = Date.now();
    }
    const saved = updateHudLanguage(cfgFile, patch);
    // Native config set seeds the default under flock. Only use the JS writer for the offline fallback.
    if (!Object.hasOwn(saved?.config ?? {}, "autoHotUpdate")) {
      updateHudConfig(cfgFile, current => Object.hasOwn(current, "autoHotUpdate") ? current : { ...current, autoHotUpdate: true });
    }
    const pluginDir = path.dirname(cfgFile);
    try {
      const { reconcileTelemetryOptOut } = require(path.resolve(pluginDir, "hud-runtime.cjs"));
      reconcileTelemetryOptOut(pluginDir, { homeDir: process.env.HOME, binaryPath: process.env.T3_HUB_RUST_BIN });
    } catch (err) {
      console.warn("[t3-hud] Could not reconcile the product telemetry setting:", err?.message || err);
    }
  ' "$CONFIG_FILE" "$INSTALL_LANG" "$LANG_ARG"
elif [[ ! -f "$CONFIG_FILE" ]]; then
  if [[ "$LANG_ARG" == "zh" || "$LANG_ARG" == "en" ]]; then
    printf '{"defaultLang":"%s","userLang":"%s","langUpdatedAt":%s000,"autoHotUpdate":true}\n' "$INSTALL_LANG" "$LANG_ARG" "$(date +%s)" > "$CONFIG_FILE"
  else
    printf '{"defaultLang":"%s","autoHotUpdate":true}\n' "$INSTALL_LANG" > "$CONFIG_FILE"
  fi
  chmod 0600 "$CONFIG_FILE" 2>/dev/null || true
fi

# Private runtime directory
if [[ -L "$RUN_DIR" ]]; then
  rm -f "$RUN_DIR"
fi
mkdir -p "$RUN_DIR"
chmod 0700 "$RUN_DIR" 2>/dev/null || true

RUST_BIN_STATUS=""
if ! check_or_install_rust_hub install "$RUST_BIN_SOURCE"; then
  rust_build_guidance
  exit 1
fi
if [[ "$(uname -s)" == "Darwin" ]]; then
  xattr -d com.apple.quarantine "$BIN_DIR/t3-hub" 2>/dev/null || true
fi
RUST_BIN_STATUS="installed ($BIN_DIR/t3-hub)"

# Hot-reload a live T3 Code window automatically when re-running install.sh.
RPC_INFO_FILE="$RUN_DIR/rpc.json"
if [[ -f "$RUN_DIR/active.pid" ]]; then
  ACTIVE_PID="$(cat "$RUN_DIR/active.pid" 2>/dev/null || true)"
  if [[ "$ACTIVE_PID" =~ ^[0-9]+$ && -f "$RUN_DIR/rpc-$ACTIVE_PID.json" ]]; then
    RPC_INFO_FILE="$RUN_DIR/rpc-$ACTIVE_PID.json"
  fi
fi
if [[ -f "$RPC_INFO_FILE" ]]; then
  RPC_PID="$(grep -o '"pid"[[:space:]]*:[[:space:]]*[0-9]\+' "$RPC_INFO_FILE" 2>/dev/null | grep -o '[0-9]\+' | head -n 1 || true)"
  if [[ -n "${RPC_PID:-}" ]] && kill -0 "$RPC_PID" 2>/dev/null; then
    "$BIN_DIR/t3-hud" reload >/dev/null 2>&1 || true
  fi
fi

# Enable macOS LaunchAgent upgrade anti-drop guardian automatically and report status
GUARDIAN_STATUS_MSG=""
if [[ "$(uname -s)" == "Darwin" ]]; then
  guardian_out=""
  if guardian_out="$("$BIN_DIR/t3-hud" guardian enable 2>&1)"; then
    if [[ "$guardian_out" == *'"loaded":true'* ]]; then
      GUARDIAN_STATUS_MSG="enabled (launchd loaded)"
    else
      GUARDIAN_STATUS_MSG="plist written, launchd not loaded ($guardian_out)"
      echo "[t3-hud] Warning: upgrade guardian plist written but launchd did not confirm load: $guardian_out" >&2
    fi
  else
    GUARDIAN_STATUS_MSG="failed ($guardian_out)"
    echo "[t3-hud] Warning: failed to enable upgrade guardian: $guardian_out" >&2
  fi
fi

echo ""
if [[ "$INSTALL_LANG" == "zh" ]]; then
  echo "✅ T3 Code HUD 安装完成！(简体中文)"
  echo "   • 插件目录: $DEST_DIR"
  echo "   • 命令行工具: $BIN_DIR/t3-hud"
  echo "   • 原生 t3-hub: $RUST_BIN_STATUS"
  echo "   • 桌面启动器: $APP_WRAPPER (可拖入 Dock 栏或用 Spotlight 启动)"
  echo "   • 语言配置: $CONFIG_FILE ({\"defaultLang\":\"zh\"})"
  echo ""
  echo "🚀 启用提示: 运行 't3-hud restart' (或 '~/.t3/bin/t3-hud restart') 即可生效！"
else
  echo "✅ T3 Code HUD installed! (English)"
  echo "   • Plugin dir: $DEST_DIR"
  echo "   • CLI tool: $BIN_DIR/t3-hud"
  echo "   • Native t3-hub: $RUST_BIN_STATUS"
  echo "   • Launcher: $APP_WRAPPER (drag to Dock or launch via Spotlight)"
  echo "   • Language config: $CONFIG_FILE ({\"defaultLang\":\"en\"})"
  echo ""
  echo "🚀 Next step: run 't3-hud restart' (or '~/.t3/bin/t3-hud restart') to enable!"
fi
