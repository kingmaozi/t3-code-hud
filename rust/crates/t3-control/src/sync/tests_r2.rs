//! Adversarial boundary and regression tests for Phase 1B R1 P1 fixes
//! (P1-3, P1-4, P1-5, P1-6).

use super::*;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use t3_core::{T3Error, sha256_hex};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

struct R2Sandbox {
    root: PathBuf,
    home: PathBuf,
    hub: PathBuf,
    userdata: PathBuf,
    project: PathBuf,
}

impl R2Sandbox {
    fn new(label: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "t3-control-sync-r2-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let hub = home.join(".t3").join("hub");
        let userdata = home.join(".t3").join("userdata");
        let project = root.join("project-alpha");
        let _ = fs::create_dir_all(&hub);
        let _ = fs::create_dir_all(&project);
        Self {
            root,
            home,
            hub,
            userdata,
            project,
        }
    }

    fn write_default_configs(&self) -> std::io::Result<()> {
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
        fs::write(self.hub.join("subagents.json"), subagents)?;
        fs::write(self.hub.join("orchestration-config.json"), orch)?;
        Ok(())
    }

    fn options(&self) -> SyncOptions {
        SyncOptions::new(&self.home, &self.hub).with_t3_userdata_dir(&self.userdata)
    }
}

impl Drop for R2Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn has_temp_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with(".t3-sync-tmp-"))
}

#[test]
fn p1_3_preflight_rejects_oversized_planned_output_with_zero_writes_or_residue()
-> Result<(), Box<dyn std::error::Error>> {
    let sb = R2Sandbox::new("p1-3-oversized-preflight");
    sb.write_default_configs()?;
    let codex_dir = sb.home.join(".codex");
    fs::create_dir_all(&codex_dir)?;
    let codex_file = codex_dir.join("AGENTS.md");

    // Existing file is valid (under 2 MiB), but appending managed blocks pushes it over 2 MiB.
    let near_limit = "x".repeat((MAX_RULE_FILE_BYTES as usize) - 128);
    fs::write(&codex_file, &near_limit)?;

    // Both `--check` and `sync` must reject in preflight with FileTooLarge.
    let check_err = run_sync(&sb.options().with_check_only(true));
    assert!(matches!(check_err, Err(T3Error::FileTooLarge { .. })));

    let sync_err = run_sync(&sb.options());
    assert!(matches!(sync_err, Err(T3Error::FileTooLarge { .. })));

    // Zero writes and zero temp residue anywhere on disk.
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    assert!(!sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md").exists());
    assert!(!sb.home.join(".claude/agents").exists());
    assert_eq!(fs::read_to_string(&codex_file)?, near_limit);
    assert!(!has_temp_files(&codex_dir));
    Ok(())
}

#[test]
fn p1_3_dirfd_cas_aborts_before_renameat_on_in_place_same_len_edit_and_rolls_back()
-> Result<(), Box<dyn std::error::Error>> {
    let sb = R2Sandbox::new("p1-3-inplace-cas");
    sb.write_default_configs()?;
    let codex_dir = sb.home.join(".codex");
    fs::create_dir_all(&codex_dir)?;
    let codex_file = codex_dir.join("AGENTS.md");
    let global_file = sb.hub.join("global-AGENTS.md");

    fs::write(&global_file, "# Original Global\n")?;
    fs::write(&codex_file, "# Initial!\n")?;

    // Mutate `codex_file` IN PLACE (same dev/ino/len, different bytes) right AFTER
    // the outer pre-write CAS check and right BEFORE `publish_atomic_with_cas`.
    let raced_path = codex_file.clone();
    let res = run_sync_with_hook(&sb.options(), |path, _idx| {
        if path == raced_path {
            let mut f = OpenOptions::new().write(true).open(&raced_path)?;
            f.seek(SeekFrom::Start(0))?;
            f.write_all(b"# Changed!\n")?;
            f.sync_all()?;
        }
        Ok(())
    });

    let err = match res {
        Ok(_) => return Err("expected CAS conflict error".into()),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(msg.contains("CAS conflict"), "unexpected error: {msg}");
    assert!(
        msg.contains("rolled back cleanly"),
        "expected clean rollback: {msg}"
    );
    // Concurrent edit preserved, zero temp files, prior writes rolled back.
    assert_eq!(fs::read_to_string(&codex_file)?, "# Changed!\n");
    assert!(!has_temp_files(&codex_dir));
    assert_eq!(fs::read_to_string(&global_file)?, "# Original Global\n");
    assert!(!sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md").exists());
    Ok(())
}

#[test]
fn p1_3_post_publish_external_replacement_is_never_clobbered_by_rollback()
-> Result<(), Box<dyn std::error::Error>> {
    // Case A: Pre-existing file replaced externally right after `renameat` before readback.
    let sb = R2Sandbox::new("p1-3-post-publish-existing");
    sb.write_default_configs()?;
    let codex_dir = sb.home.join(".codex");
    fs::create_dir_all(&codex_dir)?;
    let codex_file = codex_dir.join("AGENTS.md");
    let global_file = sb.hub.join("global-AGENTS.md");

    fs::write(&global_file, "# Original Global\n")?;
    fs::write(&codex_file, "# Before Sync\n")?;

    let ext_tmp = codex_dir.join(".external-editor-save");
    let raced = codex_file.clone();
    let res = run_sync_with_hooks(
        &sb.options(),
        |_path, _idx| Ok(()),
        |path, _idx| {
            if path == raced {
                // Simulate external editor atomically replacing the file right after our renameat.
                fs::write(&ext_tmp, "# External User Save After Publish\n")?;
                fs::rename(&ext_tmp, &raced)?;
            }
            Ok(())
        },
    );

    let err = match res {
        Ok(_) => return Err("expected post-write CAS conflict".into()),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("post-write CAS conflict"),
        "unexpected error: {msg}"
    );
    assert!(
        msg.contains("preserving external version"),
        "must report preserving external version: {msg}"
    );
    // External save MUST remain 100% untouched (rollback refused to clobber it).
    assert_eq!(
        fs::read_to_string(&codex_file)?,
        "# External User Save After Publish\n"
    );
    // Earlier writes in the same transaction MUST still roll back cleanly.
    assert_eq!(fs::read_to_string(&global_file)?, "# Original Global\n");
    assert!(!sb.hub.join("ACTIVE_ORCHESTRATION_MODE.md").exists());

    // Case B: Newly created file replaced externally right after `renameat` before readback.
    let sb2 = R2Sandbox::new("p1-3-post-publish-create");
    sb2.write_default_configs()?;
    let codex_dir2 = sb2.home.join(".codex");
    fs::create_dir_all(&codex_dir2)?;
    let codex_file2 = codex_dir2.join("AGENTS.md");
    let ext_tmp2 = codex_dir2.join(".external-editor-create");
    let raced2 = codex_file2.clone();
    let res2 = run_sync_with_hooks(
        &sb2.options(),
        |_path, _idx| Ok(()),
        |path, _idx| {
            if path == raced2 {
                fs::write(&ext_tmp2, "# External User Created File\n")?;
                fs::rename(&ext_tmp2, &raced2)?;
            }
            Ok(())
        },
    );
    assert!(res2.is_err());
    assert_eq!(
        fs::read_to_string(&codex_file2)?,
        "# External User Created File\n"
    );
    assert!(!sb2.hub.join("global-AGENTS.md").exists());
    Ok(())
}

#[test]
fn p1_3_dirfd_cas_aborts_before_unlinkat_on_concurrent_edit()
-> Result<(), Box<dyn std::error::Error>> {
    let sb = R2Sandbox::new("p1-3-remove-cas");
    sb.write_default_configs()?;
    let claude_dir = sb.home.join(".claude/agents");
    fs::create_dir_all(&claude_dir)?;
    let stale_file = claude_dir.join("retired.md");
    fs::write(
        &stale_file,
        "---\nname: retired\nt3_hub_managed: true\n---\nOld managed agent.\n",
    )?;

    let raced = stale_file.clone();
    let res = run_sync_with_hook(&sb.options(), |path, _idx| {
        if path == raced {
            fs::write(&raced, "# User Reclaimed Agent\n")?;
        }
        Ok(())
    });

    let err = match res {
        Ok(_) => return Err("expected CAS conflict before remove".into()),
        Err(e) => e,
    };
    assert!(err.to_string().contains("CAS conflict"));
    assert_eq!(fs::read_to_string(&stale_file)?, "# User Reclaimed Agent\n");
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    Ok(())
}

#[test]
fn p1_4_strict_yaml_frontmatter_rejects_unquoted_colons_and_bad_structures()
-> Result<(), Box<dyn std::error::Error>> {
    // 1. Direct unit checks: unquoted `notes: work`, bad indentation, unclosed quotes,
    //    bad flow collections, explicit block under-indent must ALL fail ownership check.
    let invalid_cases = [
        // Unquoted multiple colons after valid key
        "---\nname: worker\ndescription: notes: work\nt3_hub_managed: true\n---\nbody\n",
        // Ownership flag appearing BEFORE invalid line must NOT short-circuit
        "---\nt3_hub_managed: true\ndescription: notes: work\n---\nbody\n",
        // Trailing colon in plain scalar
        "---\nname: t3-subagent-routing\ndescription: trailing:\nt3_hub_managed: true\n---\n",
        // Unclosed double quote
        "---\nname: worker\ndescription: \"unclosed\nt3_hub_managed: true\n---\n",
        // Bad indentation in nested block mapping
        "---\nmeta:\n    a: 1\n  b: 2\nt3_hub_managed: true\n---\n",
        // Invalid colon inside nested block mapping value
        "---\nmeta:\n  note: alpha: beta\nt3_hub_managed: true\n---\n",
        // Malformed flow sequence containing colon
        "---\ntags: [a, b: c]\nt3_hub_managed: true\n---\n",
        // Malformed flow mapping with duplicate key
        "---\nmeta: {k: 1, k: 2}\nt3_hub_managed: true\n---\n",
        // Unclosed flow sequence
        "---\ntags: [a, b\nt3_hub_managed: true\n---\n",
        // Explicit block scalar indentation violation (`|2` requires >= 2 spaces)
        "---\ndescription: |2\n only-one-space\nt3_hub_managed: true\n---\n",
        // Even with legacy HTML marker in body, invalid frontmatter must fail closed
        "---\ndescription: notes: work\n---\n<!-- managed-by: t3-hub -->\nbody\n",
    ];
    for case in invalid_cases {
        assert!(
            !is_hub_managed_agent_content(case),
            "must reject invalid agent frontmatter: {case:?}"
        );
        assert!(
            !is_hub_managed_skill_content(case),
            "must reject invalid skill frontmatter: {case:?}"
        );
    }

    // Valid edge cases that MUST still pass:
    let valid_cases = [
        "---\nname: t3-subagent-routing\ndescription: \"notes: work # kept\"\nt3_hub_managed: true\n---\n",
        "---\nname: t3-subagent-routing\nhomepage: https://example.com/path\nt3_hub_managed: true\n---\n",
        "---\nname: t3-subagent-routing\ntags: [one, two]\nmeta:\n  owner: hub\n  list:\n    - item-1\n    - item-2\nt3_hub_managed: true\n---\n",
        "---\nname: t3-subagent-routing\ndescription: |2\n  colons: allowed: in block\nt3_hub_managed: true\n---\n",
    ];
    for case in valid_cases {
        assert!(
            is_hub_managed_skill_content(case),
            "must accept valid skill frontmatter: {case:?}"
        );
        assert!(
            is_hub_managed_agent_content(case),
            "must accept valid agent frontmatter: {case:?}"
        );
    }

    // 2. Full sync integration: malformed `description: notes: work` + `t3_hub_managed: true`
    //    in BOTH a stale Claude agent and an active Claude agent and a routing SKILL.md
    //    must be treated as `SkippedUnmanaged` (neither overwritten nor removed).
    let sb = R2Sandbox::new("p1-4-unmanaged-sync");
    sb.write_default_configs()?;

    let claude_dir = sb.home.join(".claude/agents");
    fs::create_dir_all(&claude_dir)?;
    let stale_bad =
        "---\nname: old-agent\ndescription: notes: work\nt3_hub_managed: true\n---\nKeep me.\n";
    let active_bad =
        "---\nname: worker\ndescription: notes: work\nt3_hub_managed: true\n---\nKeep worker.\n";
    fs::write(claude_dir.join("old-agent.md"), stale_bad)?;
    fs::write(claude_dir.join("worker.md"), active_bad)?;

    let skill_path = sb.home.join(".agents/skills/t3-subagent-routing/SKILL.md");
    if let Some(parent) = skill_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let skill_bad = "---\nname: t3-subagent-routing\ndescription: notes: work\nt3_hub_managed: true\n---\nKeep skill.\n";
    fs::write(&skill_path, skill_bad)?;

    let report = run_sync(&sb.options())?;
    assert!(report.ok);
    assert_eq!(report.removed_count, 0);
    assert_eq!(report.skipped_unmanaged_count, 3);
    assert_eq!(
        fs::read_to_string(claude_dir.join("old-agent.md"))?,
        stale_bad
    );
    assert_eq!(
        fs::read_to_string(claude_dir.join("worker.md"))?,
        active_bad
    );
    assert_eq!(fs::read_to_string(&skill_path)?, skill_bad);

    // Custom routing skill template with invalid frontmatter must fail closed.
    fs::write(sb.hub.join(CUSTOM_ROUTING_SKILL_FILENAME), skill_bad)?;
    assert!(matches!(run_sync(&sb.options()), Err(T3Error::Protocol(_))));
    Ok(())
}

#[test]
fn p1_5_project_config_removal_cleans_stale_block_and_supports_legacy_path()
-> Result<(), Box<dyn std::error::Error>> {
    let sb = R2Sandbox::new("p1-5-project-cleanup-and-legacy");
    sb.write_default_configs()?;
    fs::create_dir_all(sb.home.join(".claude"))?;

    let proj_agents = sb.project.join("AGENTS.md");
    let user_header = "# My Project Rules\n\nDo not lose this user guidance.\n";
    fs::write(&proj_agents, user_header)?;

    // Step 1: Sync with new `<project_root>/.t3/hub/subagents.json`.
    let new_proj_cfg = sb.project.join(".t3/hub/subagents.json");
    if let Some(parent) = new_proj_cfg.parent() {
        fs::create_dir_all(parent)?;
    }
    let proj_json = r#"[
  {
    "id": "db-specialist",
    "role": "implementation",
    "providerInstanceId": "muse",
    "model": "muse-ember-1.1",
    "effort": "max",
    "description": "SQLite specialist"
  }
]"#;
    fs::write(&new_proj_cfg, proj_json)?;

    let opts = sb.options().with_project_root(&sb.project);
    let r1 = run_sync(&opts)?;
    assert!(r1.ok);
    let with_block = fs::read_to_string(&proj_agents)?;
    assert!(with_block.contains(user_header));
    assert!(with_block.contains(PROJECT_SUBAGENTS_START));
    assert!(with_block.contains("| db-specialist |"));
    assert!(!run_sync(&opts.clone().with_check_only(true))?.drifted);

    // Step 2: Delete project subagents config; `--check` must detect stale project block drift
    //         (plus the 2 routing SKILL.md files that previously listed `db-specialist`).
    fs::remove_file(&new_proj_cfg)?;
    let check_stale = run_sync(&opts.clone().with_check_only(true))?;
    assert!(check_stale.drifted);
    assert_eq!(check_stale.drifted_count, 3);
    let proj_check_entry = check_stale
        .targets
        .iter()
        .find(|t| t.path == proj_agents)
        .ok_or("project AGENTS.md missing from --check targets")?;
    assert_eq!(proj_check_entry.status, SyncTargetStatus::Drifted);
    assert!(proj_check_entry.drifted);

    // Step 3: `sync` must remove ONLY the project managed block and preserve user prose.
    let r_clean = run_sync(&opts)?;
    assert!(r_clean.ok);
    let cleaned = fs::read_to_string(&proj_agents)?;
    assert!(!cleaned.contains(PROJECT_SUBAGENTS_START));
    assert!(!cleaned.contains(PROJECT_SUBAGENTS_END));
    assert!(!cleaned.contains("db-specialist"));
    assert!(cleaned.contains("# My Project Rules"));
    assert!(cleaned.contains("Do not lose this user guidance."));
    assert!(!run_sync(&opts.clone().with_check_only(true))?.drifted);

    // Step 4: Legacy Hub project config path `<hub_dir>/project-subagents/<slug>-<hash>.json`
    //         (`src/hub-subagents.cjs:1324`) must be discovered and applied.
    let legacy_path = legacy_project_subagents_path(&sb.hub, &sb.project)?;
    let canonical_project = fs::canonicalize(&sb.project)?;
    let expected_hash = &sha256_hex(canonical_project.to_string_lossy().as_bytes())[..20];
    let expected_name = format!(
        "{}-{expected_hash}.json",
        slug_from_project_root(&canonical_project)
    );
    assert_eq!(
        legacy_path.file_name().and_then(|s| s.to_str()),
        Some(expected_name.as_str())
    );
    assert!(legacy_path.starts_with(sb.hub.join(LEGACY_PROJECT_SUBAGENTS_DIR)));

    if let Some(parent) = legacy_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let legacy_json = r#"[
  {
    "id": "legacy-role",
    "role": "review",
    "providerInstanceId": "codex",
    "model": "gpt-6.2-sol",
    "effort": "high",
    "description": "Loaded from legacy Hub project-subagents store"
  }
]"#;
    fs::write(&legacy_path, legacy_json)?;

    let r_legacy = run_sync(&opts)?;
    assert!(r_legacy.ok);
    let legacy_md = fs::read_to_string(&proj_agents)?;
    assert!(legacy_md.contains(PROJECT_SUBAGENTS_START));
    assert!(legacy_md.contains("| legacy-role |"));
    assert!(legacy_md.contains("Do not lose this user guidance."));

    // Removing the legacy config must again trigger drift detection & clean removal.
    fs::remove_file(&legacy_path)?;
    assert!(run_sync(&opts.clone().with_check_only(true))?.drifted);
    let _ = run_sync(&opts)?;
    let final_md = fs::read_to_string(&proj_agents)?;
    assert!(!final_md.contains(PROJECT_SUBAGENTS_START));
    assert!(!final_md.contains("legacy-role"));
    assert!(final_md.contains("Do not lose this user guidance."));
    assert!(!run_sync(&opts.with_check_only(true))?.drifted);
    Ok(())
}

#[test]
fn p1_6_agy_sync_and_check_never_touch_gemini_md() -> Result<(), Box<dyn std::error::Error>> {
    let sb = R2Sandbox::new("p1-6-agy-no-gemini");
    sb.write_default_configs()?;
    fs::create_dir_all(sb.home.join(".claude"))?;

    // Global AGY rules directory with user GEMINI.md + existing AGENTS.md.
    let global_rules = sb.home.join(".gemini/antigravity/rules");
    fs::create_dir_all(&global_rules)?;
    let global_gemini = global_rules.join("GEMINI.md");
    let global_gemini_bytes = b"# User Global Gemini Notes\r\nDo NOT inject anything here.\r\n";
    fs::write(&global_gemini, global_gemini_bytes)?;
    fs::write(global_rules.join("AGENTS.md"), "# Global AGY Agents\n")?;

    // Instance A has both AGENTS.md and GEMINI.md.
    let inst_a_rules = sb
        .userdata
        .join("providers/antigravity/inst-a/config/rules");
    fs::create_dir_all(&inst_a_rules)?;
    let inst_a_gemini = inst_a_rules.join("GEMINI.md");
    let inst_a_gemini_bytes = b"# Instance A Custom GEMINI\nExact bytes preserved.\n";
    fs::write(&inst_a_gemini, inst_a_gemini_bytes)?;
    fs::write(inst_a_rules.join("AGENTS.md"), "# Inst A Agents\n")?;

    // Instance B has ONLY GEMINI.md (no AGENTS.md yet); sync must create AGENTS.md and leave GEMINI.md alone.
    let inst_b_rules = sb
        .userdata
        .join("providers/antigravity/inst-b/config/rules");
    fs::create_dir_all(&inst_b_rules)?;
    let inst_b_gemini = inst_b_rules.join("GEMINI.md");
    let inst_b_gemini_bytes = b"# Instance B Only GEMINI\nStill untouched.\n";
    fs::write(&inst_b_gemini, inst_b_gemini_bytes)?;

    #[cfg(unix)]
    let inos_before = (
        fs::metadata(&global_gemini)?.ino(),
        fs::metadata(&inst_a_gemini)?.ino(),
        fs::metadata(&inst_b_gemini)?.ino(),
    );

    // 1. `--check` before sync must NOT list any GEMINI.md.
    let check_before = run_sync(&sb.options().with_check_only(true))?;
    assert!(check_before.drifted);
    assert!(
        !check_before
            .targets
            .iter()
            .any(|t| t.path.file_name().and_then(|n| n.to_str()) == Some("GEMINI.md")),
        "GEMINI.md must never appear in --check targets"
    );

    // 2. `run_sync` must sync all 3 AGENTS.md files and never touch any GEMINI.md.
    let sync_report = run_sync(&sb.options())?;
    assert!(sync_report.ok);
    assert!(
        !sync_report
            .targets
            .iter()
            .any(|t| t.path.file_name().and_then(|n| n.to_str()) == Some("GEMINI.md")),
        "GEMINI.md must never appear in sync targets"
    );
    assert!(fs::read_to_string(global_rules.join("AGENTS.md"))?.contains(ORCHESTRATOR_START));
    assert!(fs::read_to_string(inst_a_rules.join("AGENTS.md"))?.contains(ORCHESTRATOR_START));
    assert!(fs::read_to_string(inst_b_rules.join("AGENTS.md"))?.contains(ORCHESTRATOR_START));

    // Exact byte-for-byte preservation + identical inodes.
    assert_eq!(fs::read(&global_gemini)?, global_gemini_bytes);
    assert_eq!(fs::read(&inst_a_gemini)?, inst_a_gemini_bytes);
    assert_eq!(fs::read(&inst_b_gemini)?, inst_b_gemini_bytes);
    #[cfg(unix)]
    {
        let inos_after = (
            fs::metadata(&global_gemini)?.ino(),
            fs::metadata(&inst_a_gemini)?.ino(),
            fs::metadata(&inst_b_gemini)?.ino(),
        );
        assert_eq!(inos_before, inos_after);
    }

    // 3. `--check` after sync is clean and still excludes GEMINI.md.
    let check_after = run_sync(&sb.options().with_check_only(true))?;
    assert!(!check_after.drifted);
    assert!(
        !check_after
            .targets
            .iter()
            .any(|t| t.path.file_name().and_then(|n| n.to_str()) == Some("GEMINI.md"))
    );
    Ok(())
}
