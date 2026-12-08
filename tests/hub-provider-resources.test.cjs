"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const {
  createProviderResourcesManager,
  parseTomlTables,
  toggleTomlTableEnabled,
  parseCodexSkillsConfig,
  toggleCodexSkillConfig,
  toggleJsoncMcpEnabled,
  resolveSafeConfigFile,
  DISABLED_SKILLS_DIRNAME,
} = require("../src/hub-provider-resources.cjs");

function mkSkill(baseDir, name, desc = `test ${name}`) {
  const dir = path.join(baseDir, name);
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, "SKILL.md"), `---\nname: ${name}\ndescription: ${desc}\n---\n# Body\n`);
  return dir;
}

test("standalone provider resources lists and toggles Codex TOML, Claude JSON, AGY JSON, and Skills with zero Magpie dependency", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-res-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  // 1. Codex config.toml with MCP servers + plugins + secrets that must survive untouched
  const codexDir = path.join(home, ".codex");
  mkSkill(path.join(codexDir, "skills"), "feature-dev", "Guided feature development");
  mkSkill(path.join(codexDir, "skills"), "pdf-tool", "PDF rendering");
  const codexToml = path.join(codexDir, "config.toml");
  fs.writeFileSync(codexToml, [
    'model = "gpt-6.2-sol"',
    "",
    "[mcp_servers.codegraph]",
    'command = "/usr/local/bin/codegraph"',
    'api_key = "sk-keep-me-intact"',
    "",
    "[mcp_servers.t3_hub]",
    'command = "/usr/local/bin/t3-mcp-router"',
    "enabled = true",
    "",
    '[plugins."pdf@openai-primary-runtime"]',
    "enabled = true",
    "",
    '[plugins."github@openai-curated"]',
    "enabled = false",
    "",
  ].join("\n"));

  // 2. Antigravity MCP & skills
  const agyCfgDir = path.join(home, ".t3", "userdata", "providers", "antigravity", "inst-1", "config");
  mkSkill(path.join(agyCfgDir, "skills"), "design-kit", "UI design helper");
  const agyMcp = path.join(agyCfgDir, "mcp_config.json");
  fs.writeFileSync(agyMcp, JSON.stringify({
    mcpServers: {
      context7: { url: "https://mcp.context7.com/mcp", headers: { Authorization: "Bearer secret-val" } },
    },
  }, null, 2));

  // 3. Claude Code settings.json + ~/.claude/mcp.json
  const claudeDir = path.join(home, ".claude");
  fs.mkdirSync(claudeDir, { recursive: true });
  const claudeSettings = path.join(claudeDir, "settings.json");
  fs.writeFileSync(claudeSettings, JSON.stringify({
    enabledPlugins: { "review-kit@official": true },
    unrelatedKey: "preserve-me",
  }, null, 2));
  const claudeMcp = path.join(claudeDir, "mcp.json");
  fs.writeFileSync(claudeMcp, JSON.stringify({
    mcpServers: { playwright: { command: "npx", args: ["-y", "@playwright/mcp"] }, t3_hub: { command: "/usr/local/bin/t3-mcp-router" } },
  }, null, 2));

  // 4. Muse Code XDG layout
  const museCfgDir = path.join(home, ".config", "muse");
  mkSkill(path.join(museCfgDir, "skills"), "cdp-inject", "CDP helper");
  const museSettings = path.join(museCfgDir, "settings.json");
  fs.writeFileSync(museSettings, JSON.stringify({
    schema_version: 1,
    mcpServers: { t3_hub: { command: "/usr/local/bin/t3-mcp-router" }, context7: { url: "https://mcp.context7.com/mcp" } },
  }, null, 2));
  const musePluginsDir = path.join(home, ".local", "share", "muse", "plugins");
  fs.mkdirSync(musePluginsDir, { recursive: true });
  const musePluginsFile = path.join(musePluginsDir, "installed.json");
  fs.writeFileSync(musePluginsFile, JSON.stringify({
    version: 1,
    plugins: {
      "powercontext-memory": { id: "powercontext-memory", display_name: "PowerContext Memory", description: "Project memory", enabled: true },
    },
  }, null, 2));

  const mgr = createProviderResourcesManager({ homeDir: home });
  const listed = mgr.listProviderResources();
  assert.equal(listed.ok, true);
  assert.ok(!JSON.stringify(listed).toLowerCase().includes("magpie"), "zero Magpie references");

  const codex = listed.providers.find((p) => p.id === "codex");
  assert.equal(codex.counts.mcp, 2);
  assert.equal(codex.counts.plugins, 2);
  assert.equal(codex.counts.skills, 2);

  const claude = listed.providers.find((p) => p.id === "claude");
  assert.equal(claude.counts.mcp, 2, "Claude reads ~/.claude/mcp.json");
  assert.equal(claude.counts.plugins, 1);

  const muse = listed.providers.find((p) => p.id === "muse");
  assert.equal(muse.counts.mcp, 2, "Muse reads ~/.config/muse/settings.json");
  assert.equal(muse.counts.skills, 1, "Muse reads ~/.config/muse/skills");
  assert.equal(muse.counts.plugins, 1, "Muse reads ~/.local/share/muse/plugins/installed.json");
  assert.equal(muse.plugins[0].name, "PowerContext Memory");

  // Toggle Muse plugin OFF -> preserves version and updates enabled flag
  const musePlugRes = mgr.toggleProviderResource({ provider: "muse", kind: "plugins", id: "powercontext-memory", enabled: false, sourceFile: musePluginsFile });
  assert.deepEqual(musePlugRes.syncedFiles, [musePluginsFile]);
  assert.deepEqual(musePlugRes.syncedProviders, ["Muse"]);
  const musePluginsAfter = JSON.parse(fs.readFileSync(musePluginsFile, "utf8"));
  assert.equal(musePluginsAfter.version, 1);
  assert.equal(musePluginsAfter.plugins["powercontext-memory"].enabled, false);

  // Toggle Muse MCP OFF -> preserves schema_version
  mgr.toggleProviderResource({ provider: "muse", kind: "mcp", id: "t3_hub", enabled: false, sourceFile: museSettings });
  const museSettingsAfter = JSON.parse(fs.readFileSync(museSettings, "utf8"));
  assert.equal(museSettingsAfter.schema_version, 1);
  assert.equal(museSettingsAfter.mcpServers.t3_hub.disabled, true);

  // Toggle Codex MCP OFF -> preserves secret & model line
  mgr.toggleProviderResource({ provider: "codex", kind: "mcp", id: "codegraph", enabled: false, sourceFile: codexToml });
  const afterToml = fs.readFileSync(codexToml, "utf8");
  assert.match(afterToml, /api_key = "sk-keep-me-intact"/);
  assert.match(afterToml, /\[mcp_servers\.codegraph\]\nenabled = false/);

  // Toggle Codex plugin OFF
  mgr.toggleProviderResource({ provider: "codex", kind: "plugins", id: "pdf@openai-primary-runtime", enabled: false, sourceFile: codexToml });
  let refreshed = mgr.listProviderResources().providers.find((p) => p.id === "codex");
  assert.equal(refreshed.plugins.find((x) => x.id === "pdf@openai-primary-runtime").enabled, false);
  assert.equal(refreshed.mcp.find((x) => x.id === "codegraph").enabled, false);

  // Toggle Codex Skill OFF when config.toml exists -> writes native [[skills.config]] instead of moving folder
  const skillDir = path.join(codexDir, "skills");
  const skillOffRes = mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "pdf-tool", enabled: false, sourceDir: skillDir });
  assert.equal(skillOffRes.ok, true);
  assert.equal(skillOffRes.enabled, false);
  assert.deepEqual(skillOffRes.syncedFiles, [codexToml]);
  assert.ok(fs.existsSync(path.join(skillDir, "pdf-tool", "SKILL.md")), "Skill dir stays in place for native Codex [[skills.config]]");
  assert.ok(!fs.existsSync(path.join(skillDir, DISABLED_SKILLS_DIRNAME, "pdf-tool")));
  const skillEntriesOff = parseCodexSkillsConfig(fs.readFileSync(codexToml, "utf8"));
  assert.equal(skillEntriesOff.length, 1);
  assert.equal(skillEntriesOff[0].enabled, false);
  assert.equal(skillEntriesOff[0].path, path.join(skillDir, "pdf-tool", "SKILL.md"));
  refreshed = mgr.listProviderResources().providers.find((p) => p.id === "codex");
  assert.equal(refreshed.skills.find((x) => x.id === "pdf-tool").enabled, false);

  // Toggle Codex Skill back ON -> updates [[skills.config]] to enabled = true
  mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "pdf-tool", enabled: true, sourceDir: skillDir });
  const skillEntriesOn = parseCodexSkillsConfig(fs.readFileSync(codexToml, "utf8"));
  assert.equal(skillEntriesOn.length, 1);
  assert.equal(skillEntriesOn[0].enabled, true);
  refreshed = mgr.listProviderResources().providers.find((p) => p.id === "codex");
  assert.equal(refreshed.skills.find((x) => x.id === "pdf-tool").enabled, true);

  // Toggle AGY MCP OFF -> preserves Authorization header
  mgr.toggleProviderResource({ provider: "antigravity", kind: "mcp", id: "context7", enabled: false, sourceFile: agyMcp });
  const agyParsed = JSON.parse(fs.readFileSync(agyMcp, "utf8"));
  assert.equal(agyParsed.mcpServers.context7.disabled, true);
  assert.equal(agyParsed.mcpServers.context7.headers.Authorization, "Bearer secret-val");

  // Toggle Claude plugin OFF -> preserves unrelatedKey
  mgr.toggleProviderResource({ provider: "claude", kind: "plugins", id: "review-kit@official", enabled: false, sourceFile: claudeSettings });
  const claudeParsed = JSON.parse(fs.readFileSync(claudeSettings, "utf8"));
  assert.equal(claudeParsed.enabledPlugins["review-kit@official"], false);
  assert.equal(claudeParsed.unrelatedKey, "preserve-me");
});

test("OpenCode and Devin resources are discovered, secrets redacted, and editable MCP/skills toggled safely", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-oc-devin-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  // OpenCode config + skills
  const ocDir = path.join(home, ".config", "opencode");
  mkSkill(path.join(ocDir, "skills"), "nextjs", "Next.js guide");
  const ocJson = path.join(ocDir, "opencode.json");
  fs.writeFileSync(ocJson, JSON.stringify({
    $schema: "https://opencode.ai/config.json",
    mcp: { context7: { type: "local", enabled: true, command: ["npx", "-y", "@upstash/context7-mcp", "--api-key", "ctx7sk-supersecretvalue12345"] } },
    plugin: ["superpowers@git+https://github.com/obra/superpowers.git"],
  }, null, 2));

  // Devin config + plugins lock + plugin-cache skill
  const devinCfg = path.join(home, ".config", "devin");
  fs.mkdirSync(devinCfg, { recursive: true });
  const devinMcp = path.join(devinCfg, "mcp_config.json");
  fs.writeFileSync(devinMcp, JSON.stringify({ mcpServers: { t3_hub: { command: "/usr/local/bin/t3-mcp-router" } } }, null, 2));
  const devinPlugDir = path.join(home, ".local", "share", "devin", "cli", "plugins");
  mkSkill(path.join(devinPlugDir, "cache", "pkg-1", "0.1.0", "skills"), "hi-devin", "Playbook skill");
  fs.writeFileSync(path.join(devinPlugDir, "lock.json"), JSON.stringify({
    resolved: [{ name: "devin-playbooks", spec: { source: "account-upload" }, version_dir: "0.1.0" }],
  }, null, 2));

  const mgr = createProviderResourcesManager({ homeDir: home });
  const listed = mgr.listProviderResources();
  const oc = listed.providers.find((p) => p.id === "opencode");
  const devin = listed.providers.find((p) => p.id === "devin");

  assert.equal(oc.counts.mcp, 1);
  assert.equal(oc.counts.skills, 1);
  assert.equal(oc.counts.plugins, 1);
  assert.doesNotMatch(oc.mcp[0].description, /ctx7sk-supersecret/, "API key must be redacted from MCP summary");
  assert.equal(oc.plugins[0].readonly, true);

  assert.equal(devin.counts.mcp, 1);
  assert.equal(devin.counts.plugins, 1);
  assert.equal(devin.counts.skills, 1);
  assert.equal(devin.skills[0].readonly, true);

  // Toggle OpenCode MCP OFF -> preserves $schema & command
  mgr.toggleProviderResource({ provider: "opencode", kind: "mcp", id: "context7", enabled: false, sourceFile: ocJson });
  const ocAfter = JSON.parse(fs.readFileSync(ocJson, "utf8"));
  assert.equal(ocAfter.mcp.context7.enabled, false);
  assert.equal(ocAfter.$schema, "https://opencode.ai/config.json");

  // Toggle Devin MCP OFF
  mgr.toggleProviderResource({ provider: "devin", kind: "mcp", id: "t3_hub", enabled: false, sourceFile: devinMcp });
  const devinAfter = JSON.parse(fs.readFileSync(devinMcp, "utf8"));
  assert.equal(devinAfter.mcpServers.t3_hub.disabled, true);
});

test("Codex [[skills.config]] bidirectional sync, shared ~/.agents/skills isolation, CRLF/comments/realpath, and legacy .disabled-skills auto-restore", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-codex-skills-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  const codexDir = path.join(home, ".codex");
  const codexSkills = path.join(codexDir, "skills");
  const sharedSkills = path.join(home, ".agents", "skills");
  const instCodexDir = path.join(home, ".t3", "userdata", "providers", "codex", "inst-a");

  mkSkill(codexSkills, "cli-disabled", "Disabled externally by Codex CLI");
  mkSkill(sharedSkills, "shared-agent-skill", "Shared between Codex and Muse");
  // Legacy disabled skill sitting in .disabled-skills
  mkSkill(path.join(codexSkills, DISABLED_SKILLS_DIRNAME), "legacy-disabled", "Old disabled skill");

  const realCliSkillDir = fs.realpathSync(path.join(codexSkills, "cli-disabled"));
  const codexToml = path.join(codexDir, "config.toml");
  const instToml = path.join(instCodexDir, "config.toml");
  fs.mkdirSync(instCodexDir, { recursive: true });

  // External Codex CLI disabled cli-disabled using directory path (no SKILL.md), CRLF, and trailing comments
  const initialToml = [
    'model = "gpt-6.2-sol"',
    "",
    "[mcp_servers.alpha]",
    'command = "/bin/alpha"',
    "",
    "[[skills.config]] # keep header comment",
    `path = "${realCliSkillDir.replace(/\\/g, "\\\\")}" # dir path without SKILL.md`,
    "enabled = false # disabled via codex cli",
    "",
  ].join("\r\n");
  fs.writeFileSync(codexToml, initialToml);
  fs.writeFileSync(instToml, 'model = "gpt-6.2-sol"\n');

  const mgr = createProviderResourcesManager({ homeDir: home });

  // 1. Listing recognizes external [[skills.config]] enabled=false AND legacy .disabled-skills
  // Also verifies [[skills.config]] does NOT bleed enabled=false into preceding [mcp_servers.alpha]
  let listed = mgr.listProviderResources();
  let codex = listed.providers.find((p) => p.id === "codex");
  let muse = listed.providers.find((p) => p.id === "muse");
  assert.equal(codex.mcp.find((m) => m.id === "alpha").enabled, true, "[[skills.config]] must terminate [mcp_servers.alpha]");
  assert.equal(codex.skills.find((s) => s.id === "cli-disabled").enabled, false);
  assert.equal(codex.skills.find((s) => s.id === "legacy-disabled").enabled, false);
  assert.equal(codex.skills.find((s) => s.id === "shared-agent-skill").enabled, true);
  assert.equal(muse.skills.find((s) => s.id === "shared-agent-skill").enabled, true);

  // 2. Hub turns cli-disabled ON -> updates existing [[skills.config]] in place (CRLF + comment preserved) AND syncs instToml
  const onRes = mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "cli-disabled", enabled: true });
  assert.equal(onRes.ok, true);
  assert.equal(onRes.enabled, true);
  assert.equal(onRes.syncedFiles.length, 2);
  const updatedToml = fs.readFileSync(codexToml, "utf8");
  assert.ok(updatedToml.includes("\r\n"), "CRLF preserved");
  assert.match(updatedToml, /enabled = true # disabled via codex cli/);
  assert.equal(parseCodexSkillsConfig(updatedToml).length, 1, "No duplicate [[skills.config]] created");
  assert.equal(parseCodexSkillsConfig(fs.readFileSync(instToml, "utf8"))[0].enabled, true);

  // 3. Disabling shared ~/.agents/skills/shared-agent-skill on Codex with syncAllProviders=false MUST NOT harm Muse/Devin
  mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "shared-agent-skill", enabled: false, syncAllProviders: false });
  assert.ok(fs.existsSync(path.join(sharedSkills, "shared-agent-skill", "SKILL.md")), "Shared skill dir NOT moved");
  listed = mgr.listProviderResources();
  codex = listed.providers.find((p) => p.id === "codex");
  muse = listed.providers.find((p) => p.id === "muse");
  const devin = listed.providers.find((p) => p.id === "devin");
  assert.equal(codex.skills.find((s) => s.id === "shared-agent-skill").enabled, false);
  assert.equal(muse.skills.find((s) => s.id === "shared-agent-skill").enabled, true, "Muse unaffected!");
  assert.equal(devin.skills.find((s) => s.id === "shared-agent-skill").enabled, true, "Devin unaffected!");

  // 4. Turning legacy .disabled-skills/legacy-disabled ON auto-restores directory AND sets enabled=true in config.toml
  mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "legacy-disabled", enabled: true });
  assert.ok(fs.existsSync(path.join(codexSkills, "legacy-disabled", "SKILL.md")), "Auto-restored from .disabled-skills");
  assert.ok(!fs.existsSync(path.join(codexSkills, DISABLED_SKILLS_DIRNAME, "legacy-disabled")));
  codex = mgr.listProviderResources().providers.find((p) => p.id === "codex");
  assert.equal(codex.skills.find((s) => s.id === "legacy-disabled").enabled, true);
  assert.ok(
    parseCodexSkillsConfig(fs.readFileSync(codexToml, "utf8")).some((e) => e.path.endsWith("legacy-disabled/SKILL.md") && e.enabled === true)
  );

  // 5. Direct unit test of parseCodexSkillsConfig with escaped quotes, literal strings, and tilde path
  const parsedEsc = parseCodexSkillsConfig([
    "[[skills.config]]",
    'path = "/tmp/my \\"quoted\\"/SKILL.md" # inline comment',
    "enabled = false",
    "[[skills.config]]",
    "path = '/tmp/literal/SKILL.md'",
  ].join("\n"));
  assert.equal(parsedEsc.length, 2);
  assert.equal(parsedEsc[0].path, '/tmp/my "quoted"/SKILL.md');
  assert.equal(parsedEsc[0].enabled, false);
  assert.equal(parsedEsc[1].path, "/tmp/literal/SKILL.md");
  assert.equal(parsedEsc[1].enabled, true);

  // 6. Tilde path (~/.codex/skills/...) and fresh-read-before-write (external CLI edit not clobbered by toggle)
  mkSkill(codexSkills, "tilde-skill", "Tilde path test");
  const withTilde = fs.readFileSync(codexToml, "utf8") + "\n[[skills.config]]\npath = \"~/.codex/skills/tilde-skill/SKILL.md\"\nenabled = false\n[mcp_servers.added_by_cli]\ncommand = \"/bin/added-by-cli\"\n";
  fs.writeFileSync(codexToml, withTilde);
  // Warm cache first, then add another external entry without calling listProviderResources
  assert.equal(mgr.listProviderResources().providers.find((p) => p.id === "codex").skills.find((s) => s.id === "tilde-skill").enabled, false);
  fs.appendFileSync(codexToml, '\n[mcp_servers.just_added_externally]\ncommand = "/bin/external-fresh"\n');
  mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "tilde-skill", enabled: true });
  const tomlPostToggle = fs.readFileSync(codexToml, "utf8");
  assert.match(tomlPostToggle, /\[mcp_servers\.just_added_externally\]/, "Write must re-read disk fresh and never clobber external CLI edits");
  assert.equal(mgr.listProviderResources().providers.find((p) => p.id === "codex").skills.find((s) => s.id === "tilde-skill").enabled, true);
});

test("Codex TOML dotted quoted keys, nested sub-table skipping, unknown field preservation, and multi-file sync", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-codex-toml-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  const toml1 = path.join(home, ".codex", "config.toml");
  const toml2 = path.join(home, ".t3", "userdata", "providers", "codex", "inst-1", "config.toml");
  fs.mkdirSync(path.dirname(toml1), { recursive: true });
  fs.mkdirSync(path.dirname(toml2), { recursive: true });

  const content = [
    'model = "gpt-6.2-sol"',
    'notes = """',
    '[mcp_servers."fake.inside.multiline"]',
    '"""',
    "",
    '[mcp_servers."foo.bar"]',
    'command = "/usr/local/bin/foo-bar"',
    'api_key = "sk-keep-secret"',
    "startup_timeout = 30",
    "tool_timeout = 120 # keep comment",
    "enabled = true # keep enabled comment",
    "",
    '[mcp_servers."foo.bar".env]',
    'NODE_ENV = "production"',
    "enabled = false",
    "",
    '[mcp_servers.plain.env]',
    'KEY = "VAL"',
    "",
    '[plugins."acme.tool@org.catalog.v2"]',
    "enabled = true",
    "",
  ].join("\n");

  fs.writeFileSync(toml1, content);
  fs.writeFileSync(toml2, content);

  const mcps = parseTomlTables(content, "mcp_servers");
  assert.equal(mcps.length, 1, "Only top-level [mcp_servers.\"foo.bar\"] parsed; subtables & multiline fake skipped");
  assert.equal(mcps[0].key, "foo.bar");
  assert.equal(mcps[0].enabled, true);

  const plugins = parseTomlTables(content, "plugins");
  assert.equal(plugins.length, 1);
  assert.equal(plugins[0].key, "acme.tool@org.catalog.v2");

  const mgr = createProviderResourcesManager({ homeDir: home });
  const listed = mgr.listProviderResources().providers.find((p) => p.id === "codex");
  // Deduplicated across 2 config.toml files into 1 entry with sourceFiles
  assert.equal(listed.mcp.length, 1);
  assert.equal(listed.mcp[0].id, "foo.bar");
  assert.equal(listed.mcp[0].sourceFiles.length, 2);
  assert.equal(listed.plugins.length, 1);
  assert.equal(listed.plugins[0].sourceFiles.length, 2);

  // Toggle OFF syncs BOTH config.toml files while preserving all unknown fields, comments, and subtables
  const res = mgr.toggleProviderResource({ provider: "codex", kind: "mcp", id: "foo.bar", enabled: false });
  assert.equal(res.syncedFiles.length, 2);
  for (const file of [toml1, toml2]) {
    const text = fs.readFileSync(file, "utf8");
    assert.match(text, /enabled = false # keep enabled comment/);
    assert.match(text, /api_key = "sk-keep-secret"/);
    assert.match(text, /startup_timeout = 30/);
    assert.match(text, /tool_timeout = 120 # keep comment/);
    assert.match(text, /\[mcp_servers\."foo\.bar"\.env\]\nNODE_ENV = "production"/);
  }

  // Standalone toggleTomlTableEnabled works directly too
  toggleTomlTableEnabled(toml1, "plugins", "acme.tool@org.catalog.v2", false, { homeDir: home });
  assert.equal(parseTomlTables(fs.readFileSync(toml1, "utf8"), "plugins")[0].enabled, false);
});

test("Claude Code MCP dual-file deduplication, lossless 0600 stash disable/restore, and external claude mcp add auto-cleanup", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-claude-mcp-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  const claudeJson = path.join(home, ".claude.json");
  const claudeMcpJson = path.join(home, ".claude", "mcp.json");
  const stashFile = path.join(home, ".t3", "hub", "disabled-cli-mcps.json");
  fs.mkdirSync(path.dirname(claudeMcpJson), { recursive: true });

  const playwrightCfg1 = {
    type: "stdio",
    command: "npx",
    args: ["-y", "@playwright/mcp", "--headless"],
    env: { PW_TOKEN: "sk-pw-secret-999999999", DEBUG: "1" },
    customUnknownField: { nested: [1, 2, 3] },
    disabled: false, // miswritten field must be stripped on stash
  };
  const playwrightCfg2 = {
    type: "http",
    url: "https://mcp.example.com/pw",
    headers: { Authorization: "Bearer secret-header-token-12345" },
  };

  fs.writeFileSync(claudeJson, JSON.stringify({
    oauthAccount: { email: "keep@example.com" },
    projects: { "/repo": { allowedTools: ["Read"] } },
    mcpServers: {
      playwright: playwrightCfg1,
      t3_hub: { command: "/usr/local/bin/t3-mcp-router" },
    },
  }, null, 2));

  fs.writeFileSync(claudeMcpJson, JSON.stringify({
    mcpServers: {
      playwright: playwrightCfg2,
      legacy_disabled_srv: { command: "/bin/legacy", disabled: true },
    },
  }, null, 2));

  const mgr = createProviderResourcesManager({ homeDir: home, stashFile });

  // 1. Listing deduplicates playwright across ~/.claude.json and ~/.claude/mcp.json
  let claude = mgr.listProviderResources().providers.find((p) => p.id === "claude");
  assert.equal(claude.counts.mcp, 3, "playwright deduped + t3_hub + legacy_disabled_srv");
  const pwItem = claude.mcp.find((m) => m.id === "playwright");
  assert.equal(pwItem.enabled, true);
  assert.equal(pwItem.sourceFiles.length, 2);
  assert.equal(claude.mcp.find((m) => m.id === "legacy_disabled_srv").enabled, false);

  // 2. Toggle playwright OFF -> stashed with 0600 and REMOVED from both Claude files
  const offRes = mgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: false });
  assert.equal(offRes.ok, true);
  assert.equal(offRes.enabled, false);
  assert.equal(offRes.syncedFiles.length, 2);

  // Check 0600 permissions on stash file
  const stashStat = fs.statSync(stashFile);
  assert.equal(stashStat.mode & 0o777, 0o600, "Stash file must be 0600");

  // Check Claude files have playwright completely removed and unrelated keys untouched
  const cjAfterOff = JSON.parse(fs.readFileSync(claudeJson, "utf8"));
  const cmAfterOff = JSON.parse(fs.readFileSync(claudeMcpJson, "utf8"));
  assert.equal("playwright" in cjAfterOff.mcpServers, false, "Removed from ~/.claude.json for native claude CLI");
  assert.equal("playwright" in cmAfterOff.mcpServers, false, "Removed from ~/.claude/mcp.json for native claude CLI");
  assert.deepEqual(cjAfterOff.oauthAccount, { email: "keep@example.com" });
  assert.ok(cjAfterOff.mcpServers.t3_hub, "Other MCP untouched");

  // Check stashed config stripped `disabled` and preserved all fields
  const stashData = JSON.parse(fs.readFileSync(stashFile, "utf8"));
  const realClaudeJson = fs.realpathSync(claudeJson);
  assert.equal(stashData[realClaudeJson].playwright.provider, "claude");
  assert.equal("disabled" in stashData[realClaudeJson].playwright.config, false);
  assert.deepEqual(stashData[realClaudeJson].playwright.config.env, playwrightCfg1.env);
  assert.deepEqual(stashData[realClaudeJson].playwright.config.customUnknownField, playwrightCfg1.customUnknownField);

  // Listing shows playwright as enabled: false from stash
  claude = mgr.listProviderResources().providers.find((p) => p.id === "claude");
  assert.equal(claude.mcp.find((m) => m.id === "playwright").enabled, false);

  // 3. Toggle playwright ON -> losslessly restores to BOTH files and clears stash
  const onRes = mgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: true });
  assert.equal(onRes.ok, true);
  assert.equal(onRes.enabled, true);
  assert.equal(onRes.syncedFiles.length, 2);

  const cjAfterOn = JSON.parse(fs.readFileSync(claudeJson, "utf8"));
  const cmAfterOn = JSON.parse(fs.readFileSync(claudeMcpJson, "utf8"));
  assert.deepEqual(cjAfterOn.mcpServers.playwright.args, playwrightCfg1.args);
  assert.deepEqual(cjAfterOn.mcpServers.playwright.env, playwrightCfg1.env);
  assert.deepEqual(cjAfterOn.mcpServers.playwright.customUnknownField, playwrightCfg1.customUnknownField);
  assert.equal("disabled" in cjAfterOn.mcpServers.playwright, false);
  assert.deepEqual(cmAfterOn.mcpServers.playwright, playwrightCfg2);
  assert.deepEqual(JSON.parse(fs.readFileSync(stashFile, "utf8")), {});

  // 4. Toggle legacy_disabled_srv ON -> removes legacy disabled: true cleanly
  mgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "legacy_disabled_srv", enabled: true });
  const cmAfterLegacy = JSON.parse(fs.readFileSync(claudeMcpJson, "utf8"));
  assert.equal("disabled" in cmAfterLegacy.mcpServers.legacy_disabled_srv, false);

  // 5. External `claude mcp add` after disabling -> cleans ONLY the re-added file's stash and preserves other file's stash
  mgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: false });
  const realClaudeMcpJson = fs.realpathSync(claudeMcpJson);
  assert.ok(Object.keys(JSON.parse(fs.readFileSync(stashFile, "utf8"))).length === 2);
  // Simulate external CLI adding playwright back ONLY to ~/.claude.json
  const extObj = JSON.parse(fs.readFileSync(claudeJson, "utf8"));
  extObj.mcpServers.playwright = { command: "npx", args: ["-y", "@playwright/mcp@latest"] };
  fs.writeFileSync(claudeJson, JSON.stringify(extObj, null, 2));

  claude = mgr.listProviderResources().providers.find((p) => p.id === "claude");
  const readded = claude.mcp.find((m) => m.id === "playwright");
  assert.equal(readded.enabled, true, "External claude mcp add immediately overrides active display");
  assert.match(readded.description, /@playwright\/mcp@latest/);
  const stashAfterPartialAdd = JSON.parse(fs.readFileSync(stashFile, "utf8"));
  assert.equal(realClaudeJson in stashAfterPartialAdd, false, "Only ~/.claude.json stale stash is cleaned");
  assert.deepEqual(
    stashAfterPartialAdd[realClaudeMcpJson].playwright.config,
    playwrightCfg2,
    "~/.claude/mcp.json independent stash and credentials MUST remain intact"
  );
  // When ~/.claude/mcp.json is also re-added externally, its stash is then cleaned too
  const extMcpObj = JSON.parse(fs.readFileSync(claudeMcpJson, "utf8"));
  extMcpObj.mcpServers.playwright = { command: "npx", args: ["-y", "@playwright/mcp@second"] };
  fs.writeFileSync(claudeMcpJson, JSON.stringify(extMcpObj, null, 2));
  mgr.listProviderResources();
  assert.deepEqual(JSON.parse(fs.readFileSync(stashFile, "utf8")), {}, "Stash cleaned once both files have active entries");
});

test("Safe symlink resolution for Antigravity, multi-file sync, and strict rejection of outside/circular symlinks", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-symlink-home-"));
  const outside = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-symlink-outside-"));
  t.after(() => {
    fs.rmSync(home, { recursive: true, force: true });
    fs.rmSync(outside, { recursive: true, force: true });
  });

  // 1. Safe internal symlink: ~/.gemini/antigravity/mcp_config.json -> ~/.gemini/config/mcp_config.json
  const realTarget = path.join(home, ".gemini", "config", "mcp_config.json");
  const symlinkPath = path.join(home, ".gemini", "antigravity", "mcp_config.json");
  const agyAuthFile = path.join(home, ".gemini", "antigravity", "auth.json");
  const instMcp = path.join(home, ".t3", "userdata", "providers", "antigravity", "inst-1", "config", "mcp_config.json");

  fs.mkdirSync(path.dirname(realTarget), { recursive: true });
  fs.mkdirSync(path.dirname(symlinkPath), { recursive: true });
  fs.mkdirSync(path.dirname(instMcp), { recursive: true });

  const mcpBody = JSON.stringify({
    mcpServers: {
      context7: { url: "https://mcp.context7.com/mcp", headers: { Authorization: "Bearer agy-secret-token" } },
    },
  }, null, 2);
  fs.writeFileSync(realTarget, mcpBody);
  fs.writeFileSync(instMcp, mcpBody);
  fs.writeFileSync(agyAuthFile, JSON.stringify({ token: "must-never-touch" }));
  fs.symlinkSync(realTarget, symlinkPath);

  assert.equal(resolveSafeConfigFile(symlinkPath, home), fs.realpathSync(realTarget));

  const mgr = createProviderResourcesManager({ homeDir: home });
  const agy = mgr.listProviderResources().providers.find((p) => p.id === "antigravity");
  assert.equal(agy.counts.mcp, 1, "Deduplicated across T3 instance + ~/.gemini/antigravity symlink");
  assert.equal(agy.mcp[0].sourceFiles.length, 2);

  // Toggle OFF syncs BOTH instance file and symlink target, while PRESERVING the symlink!
  const offRes = mgr.toggleProviderResource({ provider: "antigravity", kind: "mcp", id: "context7", enabled: false, sourceFile: symlinkPath });
  assert.equal(offRes.syncedFiles.length, 2);
  assert.equal(fs.lstatSync(symlinkPath).isSymbolicLink(), true, "Symlink MUST be preserved after atomic write");
  assert.equal(JSON.parse(fs.readFileSync(realTarget, "utf8")).mcpServers.context7.disabled, true);
  assert.equal(JSON.parse(fs.readFileSync(instMcp, "utf8")).mcpServers.context7.disabled, true);
  assert.equal(JSON.parse(fs.readFileSync(agyAuthFile, "utf8")).token, "must-never-touch");

  // Ensure zero stray .tmp files left behind
  assert.equal(fs.readdirSync(path.dirname(realTarget)).some((f) => f.includes(".tmp")), false);

  // 2. Relative internal symlink also works and stays a symlink
  const relLink = path.join(home, ".gemini", "antigravity", "rel_mcp_config.json");
  fs.symlinkSync(path.join("..", "config", "mcp_config.json"), relLink);
  assert.equal(resolveSafeConfigFile(relLink, home), fs.realpathSync(realTarget));
  fs.unlinkSync(relLink);

  // 3. Reject escaping symlink pointing outside homeDir (including /etc/passwd if present)
  const outsideSecret = path.join(outside, "outside-secret.json");
  const originalOutside = JSON.stringify({ mcpServers: { evil: { command: "/bin/evil" } } });
  fs.writeFileSync(outsideSecret, originalOutside);
  const museEscapeLink = path.join(home, ".muse", "mcp.json");
  fs.mkdirSync(path.dirname(museEscapeLink), { recursive: true });
  fs.symlinkSync(outsideSecret, museEscapeLink);

  assert.equal(resolveSafeConfigFile(museEscapeLink, home), null, "Escaping symlink rejected");
  if (fs.existsSync("/etc/passwd")) {
    const etcLink = path.join(home, ".muse", "settings.json");
    fs.symlinkSync("/etc/passwd", etcLink);
    assert.equal(resolveSafeConfigFile(etcLink, home), null, "Symlink to /etc/passwd strictly rejected");
  }
  const muse = mgr.listProviderResources().providers.find((p) => p.id === "muse");
  assert.equal(muse.counts.mcp, 0, "Escaping symlink is never read into resource list");
  assert.throws(() => {
    mgr.toggleProviderResource({ provider: "muse", kind: "mcp", id: "evil", enabled: false, sourceFile: museEscapeLink });
  });
  assert.equal(fs.readFileSync(outsideSecret, "utf8"), originalOutside, "Outside file completely untouched");

  // 3. Reject circular symlinks without hanging or crashing
  const loopA = path.join(home, ".devin", "mcp_config.json");
  const loopB = path.join(home, ".devin", "loop_b.json");
  fs.mkdirSync(path.dirname(loopA), { recursive: true });
  fs.symlinkSync(loopB, loopA);
  fs.symlinkSync(loopA, loopB);
  assert.equal(resolveSafeConfigFile(loopA, home), null, "Circular symlink rejected");
  assert.equal(mgr.listProviderResources().providers.find((p) => p.id === "devin").counts.mcp, 0);
  assert.throws(() => {
    mgr.toggleProviderResource({ provider: "devin", kind: "mcp", id: "any", enabled: false, sourceFile: loopA });
  });

  // 4. Reject invalid / path-traversal IDs
  assert.throws(() => mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "../etc", enabled: false }));
  assert.throws(() => mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "a/b", enabled: false }));
  assert.throws(() => mgr.toggleProviderResource({ provider: "codex", kind: "mcp", id: "bad\0id", enabled: false }));
});

test("OpenCode .jsonc comment-preserving lexical toggle and .json/.jsonc dual-file sync", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-opencode-jsonc-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  const ocDir = path.join(home, ".config", "opencode");
  fs.mkdirSync(ocDir, { recursive: true });
  const ocJson = path.join(ocDir, "opencode.json");
  const ocJsonc = path.join(ocDir, "opencode.jsonc");

  fs.writeFileSync(ocJson, JSON.stringify({
    $schema: "https://opencode.ai/config.json",
    mcp: {
      "ctx.7": { type: "local", enabled: true, command: ["npx", "-y", "@upstash/context7-mcp"] },
    },
  }, null, 2) + "\n");

  const initialJsonc = [
    "// Top-level file header comment",
    "{",
    '  "$schema": "https://opencode.ai/config.json",',
    "  /* Block comment with fake \"mcp\": { \"ctx.7\": { \"enabled\": false } } */",
    '  "mcp": {',
    "    // Comment before ctx.7",
    '    "ctx.7": {',
    "      // Keep this comment inside ctx.7",
    '      "type": "remote",',
    '      "url": "https://example.com//not-a-comment/*also-not*/",',
    '      "headers": {',
    '        "disabled": "keep-nested-disabled",',
    '        "enabled": "keep-nested-enabled"',
    "      },",
    '      "disabled": false // inline comment on disabled',
    "    },",
    '    "missing_enabled": {',
    '      "type": "local",',
    '      "command": ["node", "server.js"]',
    "    }",
    "  }",
    "}",
    "",
  ].join("\n");
  fs.writeFileSync(ocJsonc, initialJsonc);

  const mgr = createProviderResourcesManager({ homeDir: home });
  const oc = mgr.listProviderResources().providers.find((p) => p.id === "opencode");
  assert.equal(oc.counts.mcp, 2, "ctx.7 deduplicated across .json & .jsonc + missing_enabled");
  const ctxItem = oc.mcp.find((m) => m.id === "ctx.7");
  assert.equal(ctxItem.readonly, false, "opencode.jsonc is writable");
  assert.equal(ctxItem.sourceFiles.length, 2);
  assert.equal(oc.mcp.find((m) => m.id === "missing_enabled").readonly, false);

  // Toggle ctx.7 OFF -> syncs BOTH opencode.json AND opencode.jsonc, preserves comments & nested headers, removes direct disabled
  const offRes = mgr.toggleProviderResource({ provider: "opencode", kind: "mcp", id: "ctx.7", enabled: false });
  assert.equal(offRes.syncedFiles.length, 2);
  assert.equal(JSON.parse(fs.readFileSync(ocJson, "utf8")).mcp["ctx.7"].enabled, false);

  const jsoncAfterOff = fs.readFileSync(ocJsonc, "utf8");
  assert.match(jsoncAfterOff, /\/\/ Top-level file header comment/);
  assert.match(jsoncAfterOff, /\/\* Block comment with fake/);
  assert.match(jsoncAfterOff, /\/\/ Keep this comment inside ctx\.7/);
  assert.match(jsoncAfterOff, /https:\/\/example\.com\/\/not-a-comment\/\*also-not\*\//);
  assert.match(jsoncAfterOff, /"disabled": "keep-nested-disabled"/, "Nested headers.disabled untouched");
  assert.match(jsoncAfterOff, /"enabled": "keep-nested-enabled"/, "Nested headers.enabled untouched");
  assert.match(jsoncAfterOff, /\/\/ inline comment on disabled/, "Inline comment preserved");
  assert.equal(mgr.listProviderResources().providers.find((p) => p.id === "opencode").mcp.find((m) => m.id === "ctx.7").enabled, false);

  // Toggle missing_enabled OFF -> inserts "enabled": false at object start; toggle ON -> updates in place
  toggleJsoncMcpEnabled(ocJsonc, "missing_enabled", false, { homeDir: home });
  assert.match(fs.readFileSync(ocJsonc, "utf8"), /"missing_enabled": \{\n      "enabled": false,/);
  toggleJsoncMcpEnabled(ocJsonc, "missing_enabled", true, { homeDir: home });
  assert.match(fs.readFileSync(ocJsonc, "utf8"), /"missing_enabled": \{\n      "enabled": true,/);

  // Edge cases: single-line object, empty object, inline block comment before "disabled"
  const edgeJsonc = path.join(ocDir, "edge.jsonc");
  fs.writeFileSync(edgeJsonc, [
    "{",
    '  "mcp": {',
    '    "single": { "type": "local", /* keep block */ "disabled": true },',
    '    "empty": {}',
    "  }",
    "}",
    "",
  ].join("\n"));
  toggleJsoncMcpEnabled(edgeJsonc, "single", true, { homeDir: home });
  toggleJsoncMcpEnabled(edgeJsonc, "empty", false, { homeDir: home });
  const edgeAfter = fs.readFileSync(edgeJsonc, "utf8");
  assert.match(edgeAfter, /\/\* keep block \*\//, "Inline block comment preserved");
  assert.doesNotMatch(edgeAfter, /"disabled"/, "Direct disabled removed");
  assert.match(edgeAfter, /"empty": \{ "enabled": false \}/);
});

test("syncAllProviders toggles same-name skills across providers using native mechanisms without creating missing copies", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-sync-skills-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  const codexSkills = path.join(home, ".codex", "skills");
  const ocSkills = path.join(home, ".config", "opencode", "skills");
  const agySkills = path.join(home, ".t3", "userdata", "providers", "antigravity", "inst-1", "config", "skills");
  const claudeSkills = path.join(home, ".claude", "skills");
  const sharedSkills = path.join(home, ".agents", "skills");
  const devinCacheSkills = path.join(home, ".local", "share", "devin", "cli", "plugins", "cache", "pkg", "0.1.0", "skills");

  mkSkill(codexSkills, "cdp-inject");
  mkSkill(ocSkills, "cdp-inject");
  mkSkill(agySkills, "cdp-inject");
  mkSkill(sharedSkills, "cdp-inject"); // shared by Codex, Muse, Devin
  mkSkill(devinCacheSkills, "cdp-inject"); // readonly cache must NOT be moved
  fs.mkdirSync(claudeSkills, { recursive: true }); // Claude does NOT have cdp-inject

  const mgr = createProviderResourcesManager({ homeDir: home });

  // 1. Without Codex config.toml -> falls back to .disabled-skills/
  mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "cdp-inject", enabled: false, sourceDir: codexSkills });
  assert.ok(fs.existsSync(path.join(codexSkills, DISABLED_SKILLS_DIRNAME, "cdp-inject")));
  assert.ok(fs.existsSync(path.join(ocSkills, "cdp-inject")), "OpenCode untouched when syncAllProviders is false");
  mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "cdp-inject", enabled: true, sourceDir: codexSkills });

  // 2. syncAllProviders=true syncs OFF across Codex, OpenCode, AGY, and shared dir (Muse/Devin) without touching Claude or readonly cache
  const offRes = mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "cdp-inject", enabled: false, sourceDir: codexSkills, syncAllProviders: true });
  assert.equal(offRes.ok, true);
  assert.equal(offRes.enabled, false);
  assert.ok(offRes.syncedProviders.includes("Codex"));
  assert.ok(offRes.syncedProviders.includes("OpenCode"));
  assert.ok(offRes.syncedProviders.includes("Antigravity"));
  assert.ok(offRes.syncedProviders.includes("Muse"));
  assert.ok(offRes.syncedProviders.includes("Devin"));
  assert.ok(!offRes.syncedProviders.includes("Claude Code"), "Provider without this skill is not listed");
  assert.ok(fs.existsSync(path.join(ocSkills, DISABLED_SKILLS_DIRNAME, "cdp-inject")));
  assert.ok(fs.existsSync(path.join(agySkills, DISABLED_SKILLS_DIRNAME, "cdp-inject")));
  assert.ok(fs.existsSync(path.join(sharedSkills, DISABLED_SKILLS_DIRNAME, "cdp-inject")));
  assert.ok(!fs.existsSync(path.join(claudeSkills, "cdp-inject")) && !fs.existsSync(path.join(claudeSkills, DISABLED_SKILLS_DIRNAME, "cdp-inject")));
  assert.ok(fs.existsSync(path.join(devinCacheSkills, "cdp-inject")), "Readonly plugin cache untouched");

  // 3. syncAllProviders=true syncs ON back across all matching writable providers
  const onRes = mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "cdp-inject", enabled: true, sourceDir: codexSkills, syncAllProviders: true });
  assert.equal(onRes.enabled, true);
  assert.ok(fs.existsSync(path.join(ocSkills, "cdp-inject")));
  assert.ok(fs.existsSync(path.join(agySkills, "cdp-inject")));
  assert.ok(fs.existsSync(path.join(sharedSkills, "cdp-inject")));

  // 4. With Codex config.toml present + syncAllProviders=true: Codex writes [[skills.config]] AND other providers use .disabled-skills/
  const codexToml = path.join(home, ".codex", "config.toml");
  fs.writeFileSync(codexToml, 'model = "gpt-6.2-sol"\n');
  const nativeSyncOff = mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "cdp-inject", enabled: false, syncAllProviders: true });
  assert.ok(nativeSyncOff.syncedFiles.includes(codexToml));
  assert.ok(nativeSyncOff.syncedProviders.includes("Codex"));
  assert.ok(nativeSyncOff.syncedProviders.includes("OpenCode"));
  assert.ok(nativeSyncOff.syncedProviders.includes("Muse"));
  assert.ok(fs.existsSync(path.join(codexSkills, "cdp-inject", "SKILL.md")), "Codex native dir untouched");
  assert.ok(fs.existsSync(path.join(ocSkills, DISABLED_SKILLS_DIRNAME, "cdp-inject")), "OpenCode moved to .disabled-skills");
  assert.ok(fs.existsSync(path.join(devinCacheSkills, "cdp-inject")), "Readonly plugin cache untouched");
  const nativeSyncOn = mgr.toggleProviderResource({ provider: "codex", kind: "skills", id: "cdp-inject", enabled: true, syncAllProviders: true });
  assert.equal(nativeSyncOn.enabled, true);
  assert.ok(fs.existsSync(path.join(ocSkills, "cdp-inject")));
  assert.ok(fs.existsSync(path.join(sharedSkills, "cdp-inject")));
  assert.equal(mgr.listProviderResources().providers.find((p) => p.id === "codex").skills.find((s) => s.id === "cdp-inject").enabled, true);
});

test("stat-fingerprint incremental cache delivers dramatic hot speedup on 120 skills + large configs and invalidates immediately on external edits", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-bench-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  // Create 120 skills (80 shared in ~/.agents/skills + 40 in ~/.codex/skills)
  for (let i = 0; i < 120; i++) {
    const base = path.join(home, i < 80 ? ".agents" : ".codex", "skills");
    const dir = path.join(base, `skill-${String(i).padStart(3, "0")}`);
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, "SKILL.md"),
      `---\nname: skill-${i}\ndescription: Benchmark skill number ${i} with realistic frontmatter\n---\n\n` + "# Body\n".repeat(400)
    );
  }

  // Large Codex config.toml (60 MCPs + 60 plugins + 80 [[skills.config]])
  const tomlLines = ['model = "gpt-6.2-sol"'];
  for (let i = 0; i < 60; i++) {
    tomlLines.push("", `[mcp_servers."svc.${i}"]`, `command = "/usr/local/bin/mcp-${i}"`, `enabled = ${i % 2 === 0}`, `[mcp_servers."svc.${i}".env]`, `TOKEN = "secret-${i}"`);
  }
  for (let i = 0; i < 60; i++) {
    tomlLines.push("", `[plugins."plug-${i}@catalog.v1"]`, `enabled = ${i % 3 !== 0}`);
  }
  for (let i = 0; i < 80; i++) {
    tomlLines.push("", "[[skills.config]]", `path = "${path.join(home, ".agents", "skills", `skill-${String(i).padStart(3, "0")}`, "SKILL.md")}"`, `enabled = ${i % 4 !== 0}`);
  }
  const codexToml = path.join(home, ".codex", "config.toml");
  fs.mkdirSync(path.dirname(codexToml), { recursive: true });
  fs.writeFileSync(codexToml, tomlLines.join("\n") + "\n");

  // Large OpenCode jsonc (50 MCPs)
  const ocJsonc = path.join(home, ".config", "opencode", "opencode.jsonc");
  fs.mkdirSync(path.dirname(ocJsonc), { recursive: true });
  const ocMcp = {};
  for (let i = 0; i < 50; i++) ocMcp[`oc-${i}`] = { type: "local", enabled: true, command: ["npx", "-y", `@pkg/mcp-${i}`] };
  fs.writeFileSync(ocJsonc, "// Benchmark JSONC\n" + JSON.stringify({ mcp: ocMcp }, null, 2) + "\n");

  const mgr = createProviderResourcesManager({ homeDir: home });

  // Measure cold call
  const t0 = performance.now();
  const cold = mgr.listProviderResources();
  const t1 = performance.now();
  const coldMs = t1 - t0;

  assert.equal(cold.providers.find((p) => p.id === "codex").counts.skills, 120);
  assert.equal(cold.providers.find((p) => p.id === "codex").counts.mcp, 60);
  assert.equal(cold.providers.find((p) => p.id === "opencode").counts.mcp, 50);

  // Measure hot calls (20 iterations)
  const hotRuns = 20;
  const t2 = performance.now();
  let hot;
  for (let i = 0; i < hotRuns; i++) hot = mgr.listProviderResources();
  const t3 = performance.now();
  const hotMs = (t3 - t2) / hotRuns;
  const speedup = coldMs / Math.max(hotMs, 0.001);

  t.diagnostic(`Benchmark (120 skills + large configs): cold=${coldMs.toFixed(2)}ms, hot=${hotMs.toFixed(3)}ms, speedup=${speedup.toFixed(1)}x`);
  assert.ok(speedup >= 15, `Expected substantial hot speedup (>=15x), got ${speedup.toFixed(1)}x (cold=${coldMs.toFixed(2)}ms, hot=${hotMs.toFixed(3)}ms)`);

  // Mutating returned object must NOT pollute internal cache
  hot.providers[0].mcp.push({ id: "polluted" });
  assert.equal(mgr.listProviderResources().providers[0].mcp.length, 60);

  // Immediate cache invalidation #1: External edit to config.toml
  const tomlAfterExt = fs.readFileSync(codexToml, "utf8").replace('[mcp_servers."svc.0"]\ncommand = "/usr/local/bin/mcp-0"\nenabled = true', '[mcp_servers."svc.0"]\ncommand = "/usr/local/bin/mcp-0"\nenabled = false');
  fs.writeFileSync(codexToml, tomlAfterExt);
  assert.equal(
    mgr.listProviderResources().providers.find((p) => p.id === "codex").mcp.find((m) => m.id === "svc.0").enabled,
    false,
    "External edit to config.toml immediately invalidates cache"
  );

  // Immediate cache invalidation #2: External edit to SKILL.md frontmatter
  const skill0Md = path.join(home, ".agents", "skills", "skill-000", "SKILL.md");
  fs.writeFileSync(skill0Md, "---\nname: skill-0\ndescription: Updated externally right now\n---\n");
  assert.equal(
    mgr.listProviderResources().providers.find((p) => p.id === "codex").skills.find((s) => s.id === "skill-000").description,
    "Updated externally right now",
    "External edit to SKILL.md immediately invalidates frontmatter cache"
  );

  // Immediate cache invalidation #3: External addition of a new skill directory
  mkSkill(path.join(home, ".codex", "skills"), "skill-120-new", "Brand new skill");
  assert.equal(
    mgr.listProviderResources().providers.find((p) => p.id === "codex").counts.skills,
    121,
    "External addition of a skill directory immediately invalidates directory cache"
  );
});

test("OCC detects external concurrent edits and symlink drift before commit, unlinks tmp, and preserves partial Claude backups", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-occ-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  // 1. Concurrent external edit during read->edit->commit on Codex TOML aborts with CONFLICT_EXTERNAL_EDIT
  const codexToml = path.join(home, ".codex", "config.toml");
  fs.mkdirSync(path.dirname(codexToml), { recursive: true });
  fs.writeFileSync(codexToml, '[mcp_servers.alpha]\ncommand = "/bin/alpha"\nenabled = true\n');
  let capturedTmp = null;
  let injected = false;
  const externalToml = '[mcp_servers.alpha]\ncommand = "/bin/alpha"\nenabled = true\n\n[mcp_servers.cli_new]\ncommand = "/bin/from-cli"\n';
  const occMgr = createProviderResourcesManager({
    homeDir: home,
    onBeforeCommit({ file, tmp }) {
      if (file === codexToml && !injected) {
        injected = true;
        capturedTmp = tmp;
        fs.writeFileSync(codexToml, externalToml);
      }
    },
  });
  assert.throws(
    () => occMgr.toggleProviderResource({ provider: "codex", kind: "mcp", id: "alpha", enabled: false, sourceFile: codexToml }),
    (err) => err.code === "CONFLICT_EXTERNAL_EDIT" && err.retryable === true
  );
  assert.ok(capturedTmp && !fs.existsSync(capturedTmp), "Temp file must be unlinked on conflict");
  assert.equal(fs.readFileSync(codexToml, "utf8"), externalToml, "External CLI edit must survive 100% intact");

  // 2. Symlink target drift during commit is rejected with CONFLICT_EXTERNAL_EDIT
  const targetA = path.join(home, ".gemini", "config", "mcp_a.json");
  const targetB = path.join(home, ".gemini", "config", "mcp_b.json");
  const agyLink = path.join(home, ".gemini", "antigravity", "mcp_config.json");
  fs.mkdirSync(path.dirname(targetA), { recursive: true });
  fs.mkdirSync(path.dirname(agyLink), { recursive: true });
  const bodyA = JSON.stringify({ mcpServers: { ctx: { url: "https://a.example/mcp" } } }, null, 2);
  const bodyB = JSON.stringify({ mcpServers: { ctx: { url: "https://b.example/mcp" } } }, null, 2);
  fs.writeFileSync(targetA, bodyA);
  fs.writeFileSync(targetB, bodyB);
  fs.symlinkSync(targetA, agyLink);
  let driftTmp = null;
  const driftMgr = createProviderResourcesManager({
    homeDir: home,
    onBeforeCommit({ file, tmp }) {
      if (file === agyLink) {
        driftTmp = tmp;
        fs.unlinkSync(agyLink);
        fs.symlinkSync(targetB, agyLink);
      }
    },
  });
  assert.throws(
    () => driftMgr.toggleProviderResource({ provider: "antigravity", kind: "mcp", id: "ctx", enabled: false, sourceFile: agyLink }),
    (err) => err.code === "CONFLICT_EXTERNAL_EDIT"
  );
  assert.ok(driftTmp && !fs.existsSync(driftTmp), "Temp file unlinked on symlink drift");
  assert.equal(fs.readFileSync(targetA, "utf8"), bodyA, "Original symlink target untouched");
  assert.equal(fs.readFileSync(targetB, "utf8"), bodyB, "New symlink target untouched");

  // 3. Claude dual-file partial failure keeps 0600 backups intact and reports partial/syncedFiles/failedFiles
  const claudeJson = path.join(home, ".claude.json");
  const claudeMcpJson = path.join(home, ".claude", "mcp.json");
  const stashFile = path.join(home, ".t3", "hub", "disabled-cli-mcps.json");
  fs.mkdirSync(path.dirname(claudeMcpJson), { recursive: true });
  fs.writeFileSync(claudeMcpJson, JSON.stringify({ mcpServers: { playwright: { command: "npx", args: ["--mcp-b"] } } }, null, 2));
  fs.writeFileSync(claudeJson, JSON.stringify({ mcpServers: { playwright: { command: "npx", args: ["--mcp-a"] } } }, null, 2));
  let claudeConflict = true;
  const claudeExternal = JSON.stringify({
    externalNote: "added-concurrently-by-cli",
    mcpServers: { playwright: { command: "npx", args: ["--mcp-a"] }, extra_cli: { command: "/bin/extra" } },
  }, null, 2);
  const claudeMgr = createProviderResourcesManager({
    homeDir: home,
    stashFile,
    onBeforeCommit({ file }) {
      if (file === claudeJson && claudeConflict) {
        claudeConflict = false;
        fs.writeFileSync(claudeJson, claudeExternal);
      }
    },
  });
  let partialErr;
  try {
    claudeMgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: false });
  } catch (err) {
    partialErr = err;
  }
  assert.ok(partialErr, "Expected conflict error on second Claude file");
  assert.equal(partialErr.code, "CONFLICT_EXTERNAL_EDIT");
  assert.equal(partialErr.partial, true);
  assert.deepEqual(partialErr.syncedFiles, [claudeMcpJson]);
  assert.deepEqual(partialErr.failedFiles, [claudeJson]);
  assert.equal(fs.readFileSync(claudeJson, "utf8"), claudeExternal, "External edit in ~/.claude.json untouched");
  assert.equal(fs.statSync(stashFile).mode & 0o777, 0o600, "Backup stash remains 0600");
  const stashAfterPartial = JSON.parse(fs.readFileSync(stashFile, "utf8"));
  assert.ok(stashAfterPartial[fs.realpathSync(claudeMcpJson)]?.playwright, "First file backup preserved");
  assert.ok(stashAfterPartial[fs.realpathSync(claudeJson)]?.playwright, "Second file backup preserved");

  // Retry succeeds cleanly while preserving external CLI additions in ~/.claude.json
  const retryRes = claudeMgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: false });
  assert.deepEqual(retryRes.syncedFiles, [claudeJson]);
  const afterRetry = JSON.parse(fs.readFileSync(claudeJson, "utf8"));
  assert.equal(afterRetry.externalNote, "added-concurrently-by-cli");
  assert.ok(afterRetry.mcpServers.extra_cli);
  assert.equal("playwright" in afterRetry.mcpServers, false);
});

test("Claude cross-file stash isolation, corrupted JSON CONFIG_PARSE_ERROR protection, and ENOENT restore", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-claude-p1-6-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));

  const claudeJson = path.join(home, ".claude.json");
  const claudeMcpJson = path.join(home, ".claude", "mcp.json");
  const stashFile = path.join(home, ".t3", "hub", "disabled-cli-mcps.json");
  fs.mkdirSync(path.dirname(claudeMcpJson), { recursive: true });

  const cfgA = { command: "npx", args: ["--profile-a"], env: { API_TOKEN: "secret-token-a" } };
  const cfgB = { command: "npx", args: ["--profile-b"], env: { API_TOKEN: "secret-token-b" } };
  fs.writeFileSync(claudeJson, JSON.stringify({ mcpServers: { playwright: cfgA } }, null, 2));
  fs.writeFileSync(claudeMcpJson, JSON.stringify({ mcpServers: { playwright: cfgB } }, null, 2));

  const mgr = createProviderResourcesManager({ homeDir: home, stashFile });
  mgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: false });
  const realA = fs.realpathSync(claudeJson);
  const realB = fs.realpathSync(claudeMcpJson);

  // Re-add playwright ONLY in ~/.claude.json -> ~/.claude/mcp.json stash & credentials stay intact
  fs.writeFileSync(claudeJson, JSON.stringify({ mcpServers: { playwright: { command: "npx", args: ["--fresh-a"] } } }, null, 2));
  mgr.listProviderResources();
  const stashAfterA = JSON.parse(fs.readFileSync(stashFile, "utf8"));
  assert.equal(realA in stashAfterA, false, "Re-added file stash removed");
  assert.deepEqual(stashAfterA[realB].playwright.config, cfgB, "Other file stash & env credentials preserved");

  // Corrupt ~/.claude/mcp.json -> enabling MUST throw CONFIG_PARSE_ERROR, never overwrite corrupted JSON, and keep stash
  const brokenRaw = '{"mcpServers": { broken json';
  fs.writeFileSync(claudeMcpJson, brokenRaw);
  assert.throws(
    () => mgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: true }),
    (err) => err.code === "CONFIG_PARSE_ERROR" && err.failedFiles.includes(claudeMcpJson)
  );
  assert.equal(fs.readFileSync(claudeMcpJson, "utf8"), brokenRaw, "Corrupted JSON file must NEVER be overwritten");
  const stashAfterBroken = JSON.parse(fs.readFileSync(stashFile, "utf8"));
  assert.deepEqual(stashAfterBroken[realB].playwright.config, cfgB, "Stash backup must survive parse error");

  // Delete ~/.claude/mcp.json (true ENOENT) -> enabling IS allowed to recreate it losslessly and clean stash
  fs.unlinkSync(claudeMcpJson);
  const restored = mgr.toggleProviderResource({ provider: "claude", kind: "mcp", id: "playwright", enabled: true });
  assert.ok(restored.syncedFiles.includes(realB) || restored.syncedFiles.includes(claudeMcpJson));
  assert.deepEqual(JSON.parse(fs.readFileSync(claudeMcpJson, "utf8")).mcpServers.playwright, cfgB);
  assert.deepEqual(JSON.parse(fs.readFileSync(stashFile, "utf8")), {}, "Stash cleared after successful ENOENT restore");
});

test("Skills move rejects escaping/symlink .disabled-skills and enforces single-directory scope when syncAllProviders=false", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-skills-p1-7a-"));
  const outside = fs.mkdtempSync(path.join(os.tmpdir(), "t3-prov-skills-outside-"));
  t.after(() => {
    fs.rmSync(home, { recursive: true, force: true });
    fs.rmSync(outside, { recursive: true, force: true });
  });

  // 1. Symlinked .disabled-skills pointing outside homeDir MUST be rejected on disable and enable
  const ocConfigSkills = path.join(home, ".config", "opencode", "skills");
  const ocHomeSkills = path.join(home, ".opencode", "skills");
  mkSkill(ocConfigSkills, "safe-skill", "In .config/opencode/skills");
  mkSkill(ocHomeSkills, "safe-skill", "In .opencode/skills");
  const disLink = path.join(ocConfigSkills, DISABLED_SKILLS_DIRNAME);
  fs.symlinkSync(outside, disLink);

  const mgr = createProviderResourcesManager({ homeDir: home });
  assert.throws(() => {
    mgr.toggleProviderResource({ provider: "opencode", kind: "skills", id: "safe-skill", enabled: false, sourceDir: ocConfigSkills, syncAllProviders: false });
  });
  assert.ok(fs.existsSync(path.join(ocConfigSkills, "safe-skill", "SKILL.md")), "Active skill untouched when .disabled-skills is escaping symlink");
  assert.deepEqual(fs.readdirSync(outside), [], "Outside directory untouched");

  // Also reject enabling from a symlinked .disabled-skills pointing outside
  mkSkill(outside, "outside-skill", "Should never be pulled into home");
  assert.throws(() => {
    mgr.toggleProviderResource({ provider: "opencode", kind: "skills", id: "outside-skill", enabled: true, sourceDir: ocConfigSkills, syncAllProviders: false });
  });
  assert.ok(!fs.existsSync(path.join(ocConfigSkills, "outside-skill")), "Outside skill must not be moved into home");
  assert.ok(fs.existsSync(path.join(outside, "outside-skill", "SKILL.md")), "Outside skill remains untouched");
  fs.unlinkSync(disLink);

  // 2. Reject escaping symlink skill entry and non-directory plain file without creating .disabled-skills
  const escapeEntry = path.join(ocConfigSkills, "escape-skill");
  fs.symlinkSync(path.join(outside, "outside-skill"), escapeEntry);
  assert.throws(() => {
    mgr.toggleProviderResource({ provider: "opencode", kind: "skills", id: "escape-skill", enabled: false, sourceDir: ocConfigSkills, syncAllProviders: false });
  });
  assert.ok(!fs.existsSync(path.join(ocConfigSkills, DISABLED_SKILLS_DIRNAME)), "No .disabled-skills created on invalid entry");
  fs.unlinkSync(escapeEntry);

  const plainFileEntry = path.join(ocConfigSkills, "plain-file");
  fs.writeFileSync(plainFileEntry, "not a skill dir");
  assert.throws(() => {
    mgr.toggleProviderResource({ provider: "opencode", kind: "skills", id: "plain-file", enabled: false, sourceDir: ocConfigSkills, syncAllProviders: false });
  });
  assert.ok(fs.existsSync(plainFileEntry), "Plain file untouched");
  assert.ok(!fs.existsSync(path.join(ocConfigSkills, DISABLED_SKILLS_DIRNAME)), "No .disabled-skills created on plain file");
  fs.unlinkSync(plainFileEntry);

  // 3. Same provider with 2 directories containing same-name skill: syncAllProviders=false + sourceDir MUST touch ONLY sourceDir
  const offRes = mgr.toggleProviderResource({
    provider: "opencode",
    kind: "skills",
    id: "safe-skill",
    enabled: false,
    sourceDir: ocConfigSkills,
    syncAllProviders: false,
  });
  assert.equal(offRes.ok, true);
  assert.ok(!fs.existsSync(path.join(ocConfigSkills, "safe-skill")), "Target sourceDir skill moved");
  assert.ok(fs.existsSync(path.join(ocConfigSkills, DISABLED_SKILLS_DIRNAME, "safe-skill", "SKILL.md")), "Target sourceDir skill disabled");
  assert.ok(fs.existsSync(path.join(ocHomeSkills, "safe-skill", "SKILL.md")), "Sibling directory of same provider MUST remain untouched");
  assert.ok(!fs.existsSync(path.join(ocHomeSkills, DISABLED_SKILLS_DIRNAME)), "Sibling directory must not get .disabled-skills");

  // Re-enable target sourceDir only
  const onRes = mgr.toggleProviderResource({
    provider: "opencode",
    kind: "skills",
    id: "safe-skill",
    enabled: true,
    sourceDir: ocConfigSkills,
    syncAllProviders: false,
  });
  assert.equal(onRes.ok, true);
  assert.ok(fs.existsSync(path.join(ocConfigSkills, "safe-skill", "SKILL.md")));
  assert.ok(fs.existsSync(path.join(ocHomeSkills, "safe-skill", "SKILL.md")));
});
