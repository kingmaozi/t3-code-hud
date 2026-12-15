use super::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use t3_core::T3Error;

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    hub: PathBuf,
    userdata: PathBuf,
    project: PathBuf,
}

impl Sandbox {
    fn new(label: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "t3-control-sync-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let hub = home.join(".t3").join("hub");
        let userdata = home.join(".t3").join("userdata");
        let project = root.join("project");
        fs::create_dir_all(&hub).unwrap();
        fs::create_dir_all(&project).unwrap();
        Self {
            root,
            home,
            hub,
            userdata,
            project,
        }
    }

    fn write_default_configs(&self) {
        let subagents = r#"[
  {
    "id": "explorer",
    "name": "explorer",
    "role": "research",
    "providerInstanceId": "muse",
    "model": "muse-ember-1.1",
    "effort": "max",
    "description": "Read-only repository explorer",
    "systemPrompt": "Explore read-only.",
    "enabled": true,
    "builtin": true,
    "memoryPolicy": "off",
    "avatarColor": "teal"
  },
  {
    "id": "worker",
    "name": "worker",
    "role": "implementation",
    "providerInstanceId": "antigravity",
    "model": "gemini-4-neon",
    "effort": "high",
    "description": "Primary implementation worker",
    "systemPrompt": "Implement with tests.",
    "enabled": true,
    "builtin": true,
    "memoryPolicy": "readwrite",
    "avatarColor": "blue"
  },
  {
    "id": "disabled-agent",
    "name": "disabled-agent",
    "role": "review",
    "providerInstanceId": "codex",
    "model": "gpt-6.2-sol",
    "effort": "high",
    "description": "Disabled role",
    "systemPrompt": "Disabled.",
    "enabled": false,
    "memoryPolicy": "off",
    "avatarColor": "violet"
  }
]"#;
        let orch = r#"{
  "policyVersion": 2,
  "orchestratorMode": "off",
  "swarmMode": "off",
  "strictCommanderOnly": false,
  "maxParallelAgents": 6,
  "autoWorktreeIsolation": true
}"#;
        fs::write(self.hub.join("subagents.json"), subagents).unwrap();
        fs::write(self.hub.join("orchestration-config.json"), orch).unwrap();
    }

    fn setup_all_hosts(&self) {
        fs::create_dir_all(self.home.join(".codex")).unwrap();
        fs::create_dir_all(self.home.join(".pi/agent")).unwrap();
        fs::create_dir_all(self.home.join(".config/muse")).unwrap();
        fs::create_dir_all(self.home.join(".claude")).unwrap();
        fs::create_dir_all(self.home.join(".gemini/antigravity/rules")).unwrap();
        fs::create_dir_all(
            self.userdata
                .join("providers/antigravity/inst-a/config/rules"),
        )
        .unwrap();
        fs::create_dir_all(
            self.userdata
                .join("providers/antigravity/inst-a/config/skills"),
        )
        .unwrap();
    }

    fn options(&self) -> SyncOptions {
        SyncOptions::new(&self.home, &self.hub).with_t3_userdata_dir(&self.userdata)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Restore writable permissions on any read-only test directories before cleanup.
        #[cfg(unix)]
        {
            let codex = self.home.join(".codex");
            if codex.exists() {
                let _ = fs::set_permissions(&codex, fs::Permissions::from_mode(0o700));
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn full_sync_and_second_run_idempotency() {
    let sb = Sandbox::new("full-idempotent");
    sb.write_default_configs();
    sb.setup_all_hosts();
    // Add an existing GEMINI.md in AGY global rules; only AGENTS.md must sync while GEMINI.md stays untouched.
    fs::write(
        sb.home.join(".gemini/antigravity/rules/AGENTS.md"),
        "# AGY Global Rules\n",
    )
    .unwrap();
    let user_gemini_md = "# AGY Gemini Rules\n";
    fs::write(
        sb.home.join(".gemini/antigravity/rules/GEMINI.md"),
        user_gemini_md,
    )
    .unwrap();

    // First sync creates/updates all discovered targets.
    let opts = sb.options();
    let report1 = run_sync(&opts).unwrap();
    assert!(report1.ok);
    assert!(!report1.check_only);
    assert!(!report1.drifted);
    assert!(report1.created_count > 0);
    assert!(report1.updated_count >= 1);
    assert_eq!(report1.skipped_unmanaged_count, 0);

    // Verify all expected targets exist and carry rendered markers (excluding GEMINI.md).
    let expected_rule_files = [
        sb.hub.join("global-AGENTS.md"),
        sb.home.join(".codex/AGENTS.md"),
        sb.home.join(".pi/agent/AGENTS.md"),
        sb.home.join(".config/muse/AGENTS.md"),
        sb.home.join(".claude/CLAUDE.md"),
        sb.home.join(".gemini/antigravity/rules/AGENTS.md"),
        sb.userdata
            .join("providers/antigravity/inst-a/config/rules/AGENTS.md"),
    ];
    assert_eq!(
        fs::read_to_string(sb.home.join(".gemini/antigravity/rules/GEMINI.md")).unwrap(),
        user_gemini_md
    );
    for rf in &expected_rule_files {
        let text = fs::read_to_string(rf).unwrap();
        assert!(text.contains(ORCHESTRATOR_START), "missing orch in {rf:?}");
        assert!(
            text.contains(SUBAGENT_STOP_HEADER),
            "missing stop in {rf:?}"
        );
        assert!(
            text.contains(GLOBAL_SUBAGENTS_START),
            "missing table in {rf:?}"
        );
        assert!(text.contains("| explorer |"), "missing explorer in {rf:?}");
        assert!(text.contains("| worker |"), "missing worker in {rf:?}");
        assert!(!text.contains("disabled-agent"));
    }

    let active_mode = fs::read_to_string(sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md")).unwrap();
    assert!(active_mode.starts_with("# T3 Hub 协作分工\n\n"));
    assert!(active_mode.contains(ORCHESTRATOR_START));

    // Verify 3 routing SKILL.md copies (hub, ~/.agents, AGY instance).
    let expected_skills = [
        sb.hub.join("skills/t3-subagent-routing/SKILL.md"),
        sb.home.join(".agents/skills/t3-subagent-routing/SKILL.md"),
        sb.userdata
            .join("providers/antigravity/inst-a/config/skills/t3-subagent-routing/SKILL.md"),
    ];
    for sk in &expected_skills {
        let text = fs::read_to_string(sk).unwrap();
        assert!(is_hub_managed_skill_content(&text));
        assert!(text.contains("name: t3-subagent-routing"));
        assert!(text.contains(ROUTING_SKILL_MARKER));
    }

    // Verify enabled Claude agent files created and disabled skipped.
    let worker_agent = fs::read_to_string(sb.home.join(".claude/agents/worker.md")).unwrap();
    assert!(is_hub_managed_agent_content(&worker_agent));
    assert!(worker_agent.contains(HUB_AGENT_MARKER));
    assert!(sb.home.join(".claude/agents/explorer.md").exists());
    assert!(!sb.home.join(".claude/agents/disabled-agent.md").exists());

    // Capture inode of codex AGENTS.md to prove second run does not rewrite.
    #[cfg(unix)]
    let ino_before = fs::metadata(sb.home.join(".codex/AGENTS.md"))
        .unwrap()
        .ino();

    let report2 = run_sync(&opts).unwrap();
    assert!(report2.ok);
    assert!(!report2.drifted);
    assert_eq!(report2.created_count, 0);
    assert_eq!(report2.updated_count, 0);
    assert_eq!(report2.removed_count, 0);
    assert_eq!(report2.unchanged_count, report2.targets.len());

    #[cfg(unix)]
    {
        let ino_after = fs::metadata(sb.home.join(".codex/AGENTS.md"))
            .unwrap()
            .ino();
        assert_eq!(ino_before, ino_after, "idempotent sync must not rewrite");
    }
}

#[test]
fn check_only_drift_detection_is_strictly_read_only() {
    let sb = Sandbox::new("check-drift");
    sb.write_default_configs();
    sb.setup_all_hosts();

    let check_opts = sb.options().with_check_only(true);
    let before_report = run_sync(&check_opts).unwrap();
    assert!(before_report.ok);
    assert!(before_report.check_only);
    assert!(
        before_report.drifted,
        "unsynced sandbox must report drifted=true"
    );
    assert!(before_report.drifted_count > 0);
    assert_eq!(before_report.created_count, 0);
    assert_eq!(before_report.updated_count, 0);

    // Pure read-only guarantee: no targets or lock file created.
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    assert!(!sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md").exists());
    assert!(!sb.hub.join(".t3-sync.lock").exists());
    assert!(!sb.home.join(".codex/AGENTS.md").exists());
    assert!(!sb.home.join(".claude/agents").exists());

    // Perform real sync, then `--check` must report drifted == false (exit 0).
    let _ = run_sync(&sb.options()).unwrap();
    let clean_report = run_sync(&check_opts).unwrap();
    assert!(clean_report.ok);
    assert!(!clean_report.drifted);
    assert_eq!(clean_report.drifted_count, 0);

    // Introduce drift in one host file; `--check` must report drifted == true without fixing it.
    let codex_file = sb.home.join(".codex/AGENTS.md");
    fs::write(&codex_file, "# Externally altered without blocks\n").unwrap();
    let drifted_report = run_sync(&check_opts).unwrap();
    assert!(drifted_report.drifted);
    assert_eq!(drifted_report.drifted_count, 1);
    assert_eq!(
        fs::read_to_string(&codex_file).unwrap(),
        "# Externally altered without blocks\n"
    );
}

#[test]
fn preserves_unmanaged_prose_verbatim_and_file_mode() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new("preserve-verbatim");
    sb.write_default_configs();
    fs::create_dir_all(sb.home.join(".codex"))?;

    let codex_file = sb.home.join(".codex/AGENTS.md");
    let original = format!(
        "# Custom User Top\r\nKeep exact spacing:   \r\n{ORCHESTRATOR_START}\nold orch\n{ORCHESTRATOR_END}\r\n## Middle Prose (Untouched)\r\n{GLOBAL_SUBAGENTS_START}\nold table\n{GLOBAL_SUBAGENTS_END}\r\n# Custom User Bottom\r\n"
    );
    fs::write(&codex_file, &original)?;
    #[cfg(unix)]
    fs::set_permissions(&codex_file, fs::Permissions::from_mode(0o640))?;

    assert!(run_sync(&sb.options()).is_err());
    assert_eq!(fs::read_to_string(&codex_file)?, original);
    let report = run_sync(&sb.options().with_force(true))?;
    assert!(report.ok);

    let after = fs::read_to_string(&codex_file)?;
    assert!(after.starts_with("# Custom User Top\r\nKeep exact spacing:   \r\n"));
    assert!(after.contains(&format!(
        "{ORCHESTRATOR_END}\r\n## Middle Prose (Untouched)\r\n{GLOBAL_SUBAGENTS_START}"
    )));
    assert!(after.ends_with(&format!(
        "{GLOBAL_SUBAGENTS_END}\r\n# Custom User Bottom\r\n"
    )));
    assert!(!after.contains("old orch"));
    assert!(!after.contains("old table"));

    #[cfg(unix)]
    {
        let mode = fs::metadata(&codex_file)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "existing file mode must be preserved");
    }

    // Second run is idempotent even with CRLF surrounding prose.
    let report2 = run_sync(&sb.options())?;
    assert_eq!(report2.updated_count, 0);
    Ok(())
}

#[test]
fn protects_unmanaged_skills_and_claude_agents_and_cleans_stale_managed() {
    let sb = Sandbox::new("unmanaged-protect");
    sb.write_default_configs();

    // 1. Unmanaged user skill (explicit opt-out `t3_hub_managed: false`).
    let agents_skill = sb.home.join(".agents/skills/t3-subagent-routing/SKILL.md");
    fs::create_dir_all(agents_skill.parent().unwrap()).unwrap();
    let user_skill_body = "---\nname: t3-subagent-routing\nt3_hub_managed: false\n---\n\n<!-- t3-hub-managed-skill -->\n# My Custom Skill\n";
    fs::write(&agents_skill, user_skill_body).unwrap();

    // 2. Unmanaged skill with body HTML comment only (must NOT be treated as Hub-managed).
    let hub_skill = sb.hub.join("skills/t3-subagent-routing/SKILL.md");
    fs::create_dir_all(hub_skill.parent().unwrap()).unwrap();
    let prose_only_skill = "# Hand-written Skill\n<!-- t3-hub-managed-skill -->\n";
    fs::write(&hub_skill, prose_only_skill).unwrap();

    // 3. Unmanaged Claude agent matching enabled ID `worker`, plus custom unmanaged `my-custom.md`,
    //    plus a stale Hub-managed `retired-bot.md` (legacy HTML marker).
    let claude_dir = sb.home.join(".claude/agents");
    fs::create_dir_all(&claude_dir).unwrap();
    let user_worker = "---\nname: worker\nt3_hub_managed: false\n---\n<!-- managed-by: t3-hub -->\nUser custom worker.\n";
    let custom_agent = "# Completely custom user agent\n";
    let stale_managed = "<!-- managed-by: t3-hub -->\nOld managed agent.\n";
    fs::write(claude_dir.join("worker.md"), user_worker).unwrap();
    fs::write(claude_dir.join("my-custom.md"), custom_agent).unwrap();
    fs::write(claude_dir.join("retired-bot.md"), stale_managed).unwrap();

    assert!(!is_hub_managed_skill_content(user_skill_body));
    assert!(!is_hub_managed_skill_content(prose_only_skill));
    assert!(!is_hub_managed_agent_content(user_worker));
    assert!(is_hub_managed_agent_content(stale_managed));

    let report = run_sync(&sb.options()).unwrap();
    assert!(report.ok);
    assert_eq!(report.skipped_unmanaged_count, 4);
    assert_eq!(report.removed_count, 1);

    // Unmanaged files untouched byte-for-byte.
    assert_eq!(fs::read_to_string(&agents_skill).unwrap(), user_skill_body);
    assert_eq!(fs::read_to_string(&hub_skill).unwrap(), prose_only_skill);
    assert_eq!(
        fs::read_to_string(claude_dir.join("worker.md")).unwrap(),
        user_worker
    );
    assert_eq!(
        fs::read_to_string(claude_dir.join("my-custom.md")).unwrap(),
        custom_agent
    );
    // Managed enabled agent created, stale managed agent removed.
    assert!(claude_dir.join("explorer.md").exists());
    assert!(!claude_dir.join("retired-bot.md").exists());

    // Subsequent `--check` must report drifted == false despite skipped unmanaged files.
    let check_report = run_sync(&sb.options().with_check_only(true)).unwrap();
    assert!(!check_report.drifted);
    assert_eq!(check_report.skipped_unmanaged_count, 4);
}

#[test]
fn rejects_half_pair_duplicate_and_nested_managed_blocks() {
    let half_pair = format!("hello\n{ORCHESTRATOR_START}\nmissing end\n");
    assert!(validate_all_managed_blocks(&half_pair).is_err());

    let reversed = format!("{ORCHESTRATOR_END}\ncontent\n{ORCHESTRATOR_START}\n");
    assert!(validate_all_managed_blocks(&reversed).is_err());

    let duplicate = format!(
        "{GLOBAL_SUBAGENTS_START}\na\n{GLOBAL_SUBAGENTS_END}\n{GLOBAL_SUBAGENTS_START}\nb\n{GLOBAL_SUBAGENTS_END}\n"
    );
    assert!(validate_all_managed_blocks(&duplicate).is_err());

    let nested = format!(
        "{ORCHESTRATOR_START}\n{GLOBAL_SUBAGENTS_START}\ninner\n{GLOBAL_SUBAGENTS_END}\n{ORCHESTRATOR_END}\n"
    );
    assert!(validate_all_managed_blocks(&nested).is_err());

    let overlapping = format!(
        "{ORCHESTRATOR_START}\npart1\n{GLOBAL_SUBAGENTS_START}\nmid\n{ORCHESTRATOR_END}\npart2\n{GLOBAL_SUBAGENTS_END}\n"
    );
    assert!(validate_all_managed_blocks(&overlapping).is_err());

    // Full sync must fail closed in preflight before writing any other file.
    let sb = Sandbox::new("bad-markers");
    sb.write_default_configs();
    fs::create_dir_all(sb.home.join(".codex")).unwrap();
    fs::write(sb.home.join(".codex/AGENTS.md"), &nested).unwrap();

    let err = run_sync(&sb.options()).unwrap_err();
    assert!(matches!(err, T3Error::Protocol(_)));
    assert!(
        !sb.hub.join("global-AGENTS.md").exists(),
        "preflight marker failure must prevent any writes"
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_on_rule_files_agy_dirs_and_skills() {
    // Case 1: Symlink leaf on host rule file.
    let sb1 = Sandbox::new("symlink-leaf");
    sb1.write_default_configs();
    fs::create_dir_all(sb1.home.join(".codex")).unwrap();
    let outside = sb1.root.join("outside.md");
    fs::write(&outside, "secret").unwrap();
    symlink(&outside, sb1.home.join(".codex/AGENTS.md")).unwrap();

    let err1 = run_sync(&sb1.options()).unwrap_err();
    assert!(matches!(err1, T3Error::SymlinkEscape { .. }));
    assert_eq!(fs::read_to_string(&outside).unwrap(), "secret");
    assert!(!sb1.hub.join("global-AGENTS.md").exists());

    // Case 2: Symlinked AGY instance directory.
    let sb2 = Sandbox::new("symlink-agy");
    sb2.write_default_configs();
    let agy_root = sb2.userdata.join("providers/antigravity");
    fs::create_dir_all(&agy_root).unwrap();
    let outside_dir = sb2.root.join("outside-inst");
    fs::create_dir_all(&outside_dir).unwrap();
    symlink(&outside_dir, agy_root.join("evil-inst")).unwrap();

    let err2 = run_sync(&sb2.options()).unwrap_err();
    assert!(matches!(err2, T3Error::SymlinkEscape { .. }));
    assert!(!sb2.hub.join("global-AGENTS.md").exists());

    // Case 3: Symlinked skill ancestor directory.
    let sb3 = Sandbox::new("symlink-skill");
    sb3.write_default_configs();
    let ext_skills = sb3.root.join("ext-skills");
    fs::create_dir_all(&ext_skills).unwrap();
    symlink(&ext_skills, sb3.hub.join("skills")).unwrap();

    let err3 = run_sync(&sb3.options()).unwrap_err();
    assert!(matches!(err3, T3Error::SymlinkEscape { .. }));
}

#[test]
fn transaction_rolls_back_all_prior_writes_in_reverse_on_failure() {
    let sb = Sandbox::new("tx-rollback");
    sb.write_default_configs();
    sb.setup_all_hosts();

    // Target 0 (`global-AGENTS.md`) pre-exists with custom content and 0640 mode.
    let global_agents = sb.hub.join("global-AGENTS.md");
    let orig_global = "# Original Global Rules\n";
    fs::write(&global_agents, orig_global).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&global_agents, fs::Permissions::from_mode(0o640)).unwrap();

    // Target 1 (`ACTIVE_ORCHESTRATION_MODE.md`) does NOT exist before sync.
    let active_mode = sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md");
    assert!(!active_mode.exists());

    // Inject failure on write #2 (after target 0 updated & target 1 created).
    let err = run_sync_with_hook(&sb.options(), |_path, write_idx| {
        if write_idx == 2 {
            return Err(T3Error::Other(
                "injected mid-transaction failure".to_owned(),
            ));
        }
        Ok(())
    })
    .unwrap_err();

    assert!(err.to_string().contains("rolled back cleanly"));
    // Target 0 restored byte-for-byte with original mode.
    assert_eq!(fs::read_to_string(&global_agents).unwrap(), orig_global);
    #[cfg(unix)]
    {
        let mode = fs::metadata(&global_agents).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }
    // Target 1 deleted because it did not exist before the failed transaction.
    assert!(!active_mode.exists());
}

#[cfg(unix)]
#[test]
fn real_permission_denied_triggers_clean_rollback() {
    let sb = Sandbox::new("tx-eacces-rollback");
    sb.write_default_configs();
    let codex_dir = sb.home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    fs::write(codex_dir.join("AGENTS.md"), "# Read-only dir target\n").unwrap();
    // Directory is readable/traversable (preflight succeeds), but not writable (temp file creation fails).
    fs::set_permissions(&codex_dir, fs::Permissions::from_mode(0o500)).unwrap();

    let err = run_sync(&sb.options()).unwrap_err();
    assert!(err.to_string().contains("rolled back cleanly"));
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    assert!(!sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md").exists());
}

#[test]
fn corrupted_or_missing_global_json_fails_closed() {
    // 1. Missing subagents.json.
    let sb_missing = Sandbox::new("missing-json");
    fs::write(
        sb_missing.hub.join("orchestration-config.json"),
        r#"{"policyVersion":2,"swarmMode":"off"}"#,
    )
    .unwrap();
    assert!(run_sync(&sb_missing.options()).is_err());

    // 2. Corrupted subagents.json syntax.
    let sb_corrupt = Sandbox::new("corrupt-subagents");
    fs::write(sb_corrupt.hub.join("subagents.json"), "{not-valid-json").unwrap();
    fs::write(
        sb_corrupt.hub.join("orchestration-config.json"),
        r#"{"policyVersion":2,"swarmMode":"off"}"#,
    )
    .unwrap();
    assert!(run_sync(&sb_corrupt.options()).is_err());
    assert!(!sb_corrupt.hub.join("global-AGENTS.md").exists());

    // 3. Missing orchestration-config.json.
    let sb_no_orch = Sandbox::new("missing-orch");
    sb_no_orch.write_default_configs();
    fs::remove_file(sb_no_orch.hub.join("orchestration-config.json")).unwrap();
    assert!(run_sync(&sb_no_orch.options()).is_err());

    // 4. Retired orchestratorMode or wrong policyVersion.
    let sb_bad_orch = Sandbox::new("bad-orch");
    sb_bad_orch.write_default_configs();
    fs::write(
        sb_bad_orch.hub.join("orchestration-config.json"),
        r#"{"policyVersion":1,"swarmMode":"on","orchestratorMode":"carbon"}"#,
    )
    .unwrap();
    assert!(run_sync(&sb_bad_orch.options()).is_err());
}

#[test]
fn project_subagents_merge_and_custom_templates() {
    let sb = Sandbox::new("project-and-templates");
    sb.write_default_configs();

    // Custom orchestrator directive & custom routing skill.
    fs::write(
        sb.hub.join(CUSTOM_DIRECTIVE_FILENAME),
        "<SUBAGENT-STOP>\ncustom stop\n</SUBAGENT-STOP>\n## Custom Directive\n",
    )
    .unwrap();
    fs::write(
        sb.hub.join(CUSTOM_ROUTING_SKILL_FILENAME),
        "---\nname: t3-subagent-routing\ndescription: \"custom\"\nt3_hub_managed: true\n---\n\n<!-- t3-hub-managed-skill -->\n# Custom Skill Body\n",
    )
    .unwrap();

    // Project subagent override: override `worker` model and add `db-specialist`.
    let proj_hub = sb.project.join(".t3/hub");
    fs::create_dir_all(&proj_hub).unwrap();
    fs::write(
        proj_hub.join("subagents.json"),
        r#"[
  {
    "id": "worker",
    "role": "implementation",
    "providerInstanceId": "codex",
    "model": "gpt-6.2-sol",
    "effort": "high",
    "description": "Project-overridden worker",
    "overridesGlobal": true
  },
  {
    "id": "db-specialist",
    "role": "implementation",
    "providerInstanceId": "muse",
    "model": "muse-ember-1.1",
    "effort": "max",
    "description": "SQLite & schema specialist"
  }
]"#,
    )
    .unwrap();

    let opts = sb.options().with_project_root(&sb.project);
    let report = run_sync(&opts).unwrap();
    assert!(report.ok);

    let global_md = fs::read_to_string(sb.hub.join("global-AGENTS.md")).unwrap();
    assert!(global_md.contains("## Custom Directive"));

    let skill_md = fs::read_to_string(sb.hub.join("skills/t3-subagent-routing/SKILL.md")).unwrap();
    assert!(skill_md.contains("# Custom Skill Body"));

    let proj_md = fs::read_to_string(sb.project.join("AGENTS.md")).unwrap();
    assert!(proj_md.contains(PROJECT_SUBAGENTS_START));
    assert!(proj_md.contains("| db-specialist |"));
    assert!(proj_md.contains("codex / gpt-6.2-sol"));

    // Verify oversized custom template (>64KB) fails closed.
    let oversized = "a".repeat((MAX_CUSTOM_TEMPLATE_BYTES as usize) + 1);
    fs::write(sb.hub.join(CUSTOM_DIRECTIVE_FILENAME), oversized).unwrap();
    let err = run_sync(&opts).unwrap_err();
    assert!(matches!(err, T3Error::FileTooLarge { .. }));
}

#[test]
fn symlink_check_rejects_relative_and_parent_traversal_paths() {
    assert!(assert_no_symlink_path(Path::new("relative/path.md")).is_err());
    assert!(assert_no_symlink_path(Path::new("/tmp/../etc/passwd")).is_err());
}

#[test]
fn frontmatter_ownership_parser_edge_cases() {
    // Valid multiline block scalar followed by boolean true.
    let multiline = "---\nname: t3-subagent-routing\ndescription: |\n  line one\n  line two\nt3_hub_managed: true\n---\nbody\n";
    assert!(is_hub_managed_skill_content(multiline));
    assert!(is_hub_managed_agent_content(multiline));

    // Quoted string "true" is NOT boolean true.
    let string_true = "---\nname: t3-subagent-routing\nt3_hub_managed: \"true\"\n---\n";
    assert!(!is_hub_managed_skill_content(string_true));
    assert!(!is_hub_managed_agent_content(string_true));

    // Duplicate key or merge key fails closed.
    let dup_key = "---\nt3_hub_managed: false\nt3_hub_managed: true\n---\n";
    assert!(!is_hub_managed_skill_content(dup_key));
    let merge_key = "---\n<<: *base\nt3_hub_managed: true\n---\n";
    assert!(!is_hub_managed_skill_content(merge_key));

    // Legacy HTML marker only valid on very first body line.
    let buried_html = "intro line\n<!-- managed-by: t3-hub -->\n";
    assert!(!is_hub_managed_agent_content(buried_html));
    let after_fm_html = "---\nname: legacy\n---\n<!-- managed-by: t3-hub -->\nbody\n";
    assert!(is_hub_managed_agent_content(after_fm_html));
}

#[test]
fn config_validation_and_project_disable_override() {
    // Object-wrapped items & subagents accepted.
    let wrapped = r#"{"items":[{"id":"worker","providerInstanceId":"muse","model":"muse-ember-1.1","effort":"max"}]}"#;
    let parsed = parse_subagents_json(wrapped, false).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].id, "worker");

    // Duplicate id rejected.
    let dup = r#"[{"id":"a","providerInstanceId":"muse","model":"m","effort":"max"},{"id":"a","providerInstanceId":"muse","model":"m","effort":"max"}]"#;
    assert!(parse_subagents_json(dup, false).is_err());

    // Invalid effort for antigravity ("max" disallowed) rejected.
    let bad_eff =
        r#"[{"id":"a","providerInstanceId":"antigravity","model":"gemini-4-neon","effort":"max"}]"#;
    assert!(parse_subagents_json(bad_eff, false).is_err());

    // Path traversal id rejected.
    let bad_id = r#"[{"id":"../evil","providerInstanceId":"muse","model":"m","effort":"max"}]"#;
    assert!(parse_subagents_json(bad_id, false).is_err());

    // Project disabled override hides global subagent from effective list.
    let proj_disable = r#"[{"id":"worker","providerInstanceId":"muse","model":"muse-ember-1.1","effort":"max","enabled":false,"overridesGlobal":true}]"#;
    let proj_items = parse_subagents_json(proj_disable, true).unwrap();
    let eff = merge_effective_subagents(&parsed, &proj_items);
    assert!(eff.is_empty());
}

#[test]
fn cas_conflict_mid_transaction_aborts_and_preserves_external_edit() {
    let sb = Sandbox::new("cas-conflict");
    sb.write_default_configs();
    fs::create_dir_all(sb.home.join(".codex")).unwrap();
    let codex_file = sb.home.join(".codex/AGENTS.md");
    fs::write(&codex_file, "# Initial\n").unwrap();

    // Mutate codex_file right before write #2 (after global-AGENTS.md & ACTIVE_ORCHESTRATION_MODE.md).
    let target_to_race = codex_file.clone();
    let err = run_sync_with_hook(&sb.options(), |path, write_idx| {
        if write_idx == 1 {
            // While write #1 is about to run, externally edit codex_file before its CAS check.
            fs::write(&target_to_race, "# External Concurrent Edit\n").unwrap();
        }
        let _ = path;
        Ok(())
    })
    .unwrap_err();

    assert!(err.to_string().contains("CAS conflict"));
    assert!(err.to_string().contains("rolled back cleanly"));
    // External concurrent edit is preserved untouched, and earlier writes were rolled back.
    assert_eq!(
        fs::read_to_string(&codex_file).unwrap(),
        "# External Concurrent Edit\n"
    );
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    assert!(!sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md").exists());
}

#[test]
fn swarm_on_mode_and_unmarked_legacy_stop_header_rejection() {
    let sb = Sandbox::new("swarm-on-legacy-stop");
    sb.write_default_configs();
    fs::write(
        sb.hub.join("orchestration-config.json"),
        r#"{"policyVersion":2,"swarmMode":"on"}"#,
    )
    .unwrap();

    // First verify swarmMode=on renders ON directives and skill.
    let report = run_sync(&sb.options()).unwrap();
    assert!(report.ok);
    let global_md = fs::read_to_string(sb.hub.join("global-AGENTS.md")).unwrap();
    assert!(global_md.contains("T3 蜂群总指挥（ON）"));
    let skill_md = fs::read_to_string(sb.hub.join("skills/t3-subagent-routing/SKILL.md")).unwrap();
    assert!(skill_md.contains("## 协作模式（ON）"));

    // Next verify unmarked legacy <SUBAGENT-STOP> in a host file aborts fail-closed.
    fs::create_dir_all(sb.home.join(".codex")).unwrap();
    fs::write(
        sb.home.join(".codex/AGENTS.md"),
        format!("# Header\n{SUBAGENT_STOP_HEADER}\n"),
    )
    .unwrap();
    let err = run_sync(&sb.options()).unwrap_err();
    assert!(matches!(err, T3Error::Protocol(_)));
}

mod custom;
