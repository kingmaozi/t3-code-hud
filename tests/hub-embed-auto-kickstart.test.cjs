"use strict";

const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const macTest = process.platform === "darwin" ? test : test.skip;
const cli = path.resolve(__dirname, "../bin/t3-hud");

function fixture(t) {
  const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "hud embed ")));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const bin = path.join(home, ".local/bin");
  const plugin = path.join(home, ".t3/hud-plugin");
  const script = path.join(plugin, "embed-server.py");
  const runDir = path.join(plugin, "run");
  const stamp = path.join(runDir, "embed-server-applied.sha256");
  const log = path.join(home, "calls");
  const target = "gui/" + process.getuid() + "/com.t3tools.powercontext-embed";
  const print = "print " + target;
  const kick = "kickstart -k " + target;
  fs.mkdirSync(plugin, { recursive: true });
  fs.mkdirSync(bin, { recursive: true });
  fs.writeFileSync(script, "# new embed server\n");
  function stub(name, body) {
    const file = path.join(bin, name);
    fs.writeFileSync(file, "#!/bin/sh\n" + body + "\n", { mode: 0o700 });
    return file;
  }
  const native = stub("t3-hub", `
    [ "$1" = guardian ] && [ "$7" = --json ] || exit 2
    printf '%s\\n' '{"ok":true}'
  `);
  stub("launchctl", `
    echo "$*" >> "$HOME/calls"
    case "$1" in
      print)
        [ "$SERVICE" != unloaded ] || { echo "not loaded" >&2; exit 3; }
        script="$HOME/.t3/hud-plugin/embed-server.py"
        echo "arguments = {"
        echo "    /usr/bin/python3"
        if [ "$SERVICE" = custom ]; then
          echo "    $script.custom"
        else
          echo "    $script  "
        fi
        echo "}"
        echo "other = {"
        echo "    $script"
        echo "}"
        [ "$SERVICE" = stopped ] || echo "  pid = 12345"
        ;;
      kickstart)
        echo "mock kickstart output"
        [ "$SERVICE" != fail ] || exit 5
        ;;
      *) exit 6 ;;
    esac
  `);
  stub("ps", `
    [ "$*" = "-o etime= -p 12345" ] || exit 2
    echo "  $ELAPSED"
  `);
  function run(mode = "auto-follow", service = "loaded", elapsed = "10:00") {
    fs.writeFileSync(log, "");
    const result = spawnSync("/bin/bash", [cli, "guardian", mode], {
      env: { HOME: home, PATH: bin + ":/usr/bin:/bin", T3_HUB_RUST_BIN: native, SERVICE: service, ELAPSED: elapsed },
      encoding: "utf8", timeout: 5000,
    });
    assert.equal(result.status, 0, result.error?.message || result.stderr);
    assert.equal(result.stdout, '{"ok":true}\n');
    assert.equal(result.stderr, "");
    return fs.readFileSync(log, "utf8").split("\n").filter(Boolean);
  }
  function checkStamp() {
    const sha = createHash("sha256").update(fs.readFileSync(script)).digest("hex");
    assert.equal(fs.readFileSync(stamp, "utf8"), sha + "\n");
    assert.equal(fs.statSync(stamp).mode & 0o777, 0o600);
  }
  return { home, run, script, runDir, stamp, checkStamp, print, kick };
}

macTest("first upgrade restarts only the older embed process and preserves guardian JSON", t => {
  const f = fixture(t);
  assert.deepEqual(f.run(), [f.print, f.kick]);
  assert.equal(fs.statSync(f.runDir).mode & 0o777, 0o700);
  f.checkStamp();
});

macTest("unchanged script skips launchctl entirely, changed script updates the stamp", t => {
  const f = fixture(t);
  assert.deepEqual(f.run(), [f.print, f.kick]);
  assert.deepEqual(f.run(), []);
  fs.appendFileSync(f.script, "# next release\n");
  assert.deepEqual(f.run("plist-changed", "loaded", "00:00"), [f.print, f.kick]);
  f.checkStamp();
  assert.deepEqual(f.run("upgrade-handoff"), []);
});

macTest("first check compares the script mtime with MM:SS, HH:MM:SS and DD-HH:MM:SS process ages", t => {
  const f = fixture(t);
  for (const [age, elapsed, restart] of [
    [3600, "09:08", false], [3600, "02:09:08", true], [86400, "02-00:00:01", true],
  ]) {
    const mtime = Date.now() / 1000 - age;
    fs.utimesSync(f.script, mtime, mtime);
    assert.deepEqual(f.run("upgrade-handoff", "loaded", elapsed), restart ? [f.print, f.kick] : [f.print]);
    f.checkStamp();
    assert.deepEqual(f.run(), []);
    fs.unlinkSync(f.stamp);
  }
  assert.deepEqual(f.run("auto-follow", "stopped"), [f.print]);
  f.checkStamp();
  fs.appendFileSync(f.script, "# upgraded while stopped\n");
  assert.deepEqual(f.run("auto-follow", "stopped"), [f.print]);
  f.checkStamp();
  assert.deepEqual(f.run("auto-follow", "stopped"), []);
});

macTest("top-level upgrade-handoff command syncs stale embed service without polluting JSON stdout", t => {
  const f = fixture(t);
  const result = spawnSync("/bin/bash", [cli, "upgrade-handoff"], {
    env: {
      HOME: f.home,
      PATH: path.join(f.home, ".local/bin") + ":/usr/bin:/bin",
      T3_HUB_RUST_BIN: path.join(f.home, ".local/bin/t3-hub"),
      SERVICE: "loaded",
      ELAPSED: "10:00",
    },
    encoding: "utf8", timeout: 5000,
  });
  assert.equal(result.status, 0, result.error?.message || result.stderr);
  assert.equal(result.stdout, '{"ok":true}\n');
  assert.equal(result.stderr, "");
  const calls = fs.readFileSync(path.join(f.home, "calls"), "utf8").split("\n").filter(Boolean);
  assert.deepEqual(calls, [f.print, f.kick]);
  f.checkStamp();
});

macTest("unloaded job and a custom script with a matching path outside arguments are ignored", t => {
  const f = fixture(t);
  for (const service of ["unloaded", "custom"]) {
    assert.deepEqual(f.run("auto-follow", service), [f.print]);
    assert.equal(fs.existsSync(f.stamp), false);
  }
  assert.deepEqual(f.run("status"), []);
  fs.unlinkSync(f.script);
  assert.deepEqual(f.run(), []);
});

macTest("failed kickstart leaves no stamp and the next guardian tick retries", t => {
  const f = fixture(t);
  assert.deepEqual(f.run("auto-follow", "fail"), [f.print, f.kick]);
  assert.equal(fs.existsSync(f.stamp), false);
  assert.deepEqual(f.run(), [f.print, f.kick]);
  f.checkStamp();
  const previous = fs.readFileSync(f.stamp, "utf8");
  fs.appendFileSync(f.script, "# update\n");
  assert.deepEqual(f.run("auto-follow", "fail"), [f.print, f.kick]);
  assert.equal(fs.readFileSync(f.stamp, "utf8"), previous);
});

for (const name of ["stamp", "script", "runDir"]) {
  macTest("refuses a symlink at " + name + " before calling launchctl", t => {
    const f = fixture(t);
    fs.mkdirSync(f.runDir);
    fs.writeFileSync(f.stamp, "old\n");
    const file = f[name];
    fs.renameSync(file, file + ".real");
    fs.symlinkSync(file + ".real", file);
    assert.deepEqual(f.run(), []);
    assert.ok(fs.lstatSync(file).isSymbolicLink());
    assert.equal(fs.readFileSync(f.stamp, "utf8"), "old\n");
  });
}
