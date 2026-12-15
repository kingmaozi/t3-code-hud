//! Issue #41. All hosts and configuration live inside the per-test sandbox.
use super::*;
use serde_json::Value;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SKILL_DIRS: [&str; 4] = [
    ".claude/skills",
    ".codex/skills",
    ".config/muse/skills",
    ".gemini/config/skills",
];
const SKILL: &str = "t3-subagent-routing/SKILL.md";
const STATE: &str = "sync-state.json";
const CUSTOM_SKILL: &str =
    "---\nname: t3-subagent-routing\nt3_hub_managed: true\n---\n\n# My routing\n";

fn setup(label: &str) -> Sandbox {
    let sb = Sandbox::new(label);
    sb.write_default_configs();
    sb.setup_all_hosts();
    sb
}

fn table(body: &str) -> String {
    format!("{GLOBAL_SUBAGENTS_START}\n{body}\n{GLOBAL_SUBAGENTS_END}")
}

fn directive(body: &str) -> String {
    format!("{ORCHESTRATOR_START}\n{body}\n{ORCHESTRATOR_END}")
}

fn conflict(opts: &SyncOptions) -> Result<Value, Box<dyn std::error::Error>> {
    let mut writes = 0;
    let result = run_sync_with_hook(opts, |_, _| {
        writes += 1;
        Ok(())
    });
    assert_eq!(writes, 0);
    let error = result.err().ok_or("manual edits should block sync")?;
    let diagnostic: Value = serde_json::from_str(&error.to_string())?;
    assert_eq!(diagnostic["error"], "managed_block_conflict");
    assert_eq!(diagnostic["ok"], false);
    assert!(diagnostic["hint"].to_string().contains("--adopt-custom"));
    assert!(diagnostic["hint"].to_string().contains("--force"));
    Ok(diagnostic)
}

#[test]
fn optional_host_skills_require_existing_roots_and_deduplicate_extra_paths() -> TestResult {
    let sb = setup("optional-host-skills");
    run_sync(&sb.options())?;
    for rel in SKILL_DIRS {
        let root = sb.home.join(rel);
        assert!(!root.exists());
        fs::create_dir_all(root)?;
    }
    let extra = sb.home.join(SKILL_DIRS[0]).join(SKILL);
    let opts = sb.options().with_extra_skill_paths(vec![extra]);
    let check = run_sync(&opts.clone().with_check_only(true))?;
    assert_eq!(check.drifted_count, 4);
    let report = run_sync(&opts)?;
    let expected = fs::read(sb.hub.join("skills").join(SKILL))?;
    for rel in SKILL_DIRS {
        let path = sb.home.join(rel).join(SKILL);
        assert_eq!(fs::read(&path)?, expected);
        assert_eq!(
            report
                .targets
                .iter()
                .filter(|item| item.path == path
                    && item.kind == TargetKind::RoutingSkill
                    && item.status == SyncTargetStatus::Created)
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
#[cfg(unix)]
fn symlinked_host_roots_packages_templates_and_state_abort_before_writes() -> TestResult {
    let sb = setup("symlink-escape");
    let outside = sb.root.join("outside");
    fs::create_dir_all(&outside)?;
    let mut paths = vec![
        sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME),
        sb.hub.join(STATE),
    ];
    for rel in SKILL_DIRS {
        let root = sb.home.join(rel);
        paths.push(root.clone());
        paths.push(root.join(ROUTING_SKILL_NAME));
    }
    for path in paths {
        fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
        symlink(&outside, &path)?;
        assert!(
            matches!(
                run_sync(&sb.options().with_force(true)),
                Err(T3Error::SymlinkEscape { .. })
            ),
            "{path:?}"
        );
        fs::remove_file(path)?;
        assert!(!sb.hub.join("global-AGENTS.md").exists());
        assert_eq!(fs::read_dir(&outside)?.count(), 0);
    }
    Ok(())
}

#[test]
fn custom_table_accepts_body_or_wrapped_markdown_and_rejects_unsafe_input() -> TestResult {
    let sb = setup("custom-table");
    let path = sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME);
    let body = "## Roles\n| Role | Purpose |\n|---|---|\n| QA | test |";
    let wrapped = table(body);
    for invalid in [
        String::new(),
        table("  "),
        format!("{wrapped} outer prose"),
        format!("{GLOBAL_SUBAGENTS_START}\nhalf"),
        format!("{wrapped}\n{wrapped}"),
        directive("unexpected"),
        table(&directive("nested")),
        "x".repeat(MAX_CUSTOM_TEMPLATE_BYTES as usize + 1),
    ] {
        fs::write(&path, invalid)?;
        assert!(run_sync(&sb.options()).is_err());
        assert!(!sb.hub.join("global-AGENTS.md").exists());
    }
    for input in [body, &wrapped] {
        fs::write(&path, input)?;
        let loaded = load_sync_config(&sb.hub, None)?;
        assert_eq!(loaded.custom_subagents_table.text(), Some(input));
        let report = run_sync(&sb.options())?;
        for item in report.targets.iter().filter(|item| {
            matches!(
                item.kind,
                TargetKind::GlobalAgentsMd | TargetKind::HostRuleFile | TargetKind::AgyRuleFile
            )
        }) {
            let text = fs::read_to_string(&item.path)?;
            assert!(text.contains(&wrapped));
            assert!(!text.contains("| id | role | target | memoryPolicy |"));
            assert_eq!(text.matches(GLOBAL_SUBAGENTS_START).count(), 1);
        }
    }
    Ok(())
}

#[test]
fn detect_and_adopt_three_block_types_without_importing_unmanaged_prose() -> TestResult {
    let sb = setup("adopt-three");
    let codex = sb.home.join(".codex/AGENTS.md");
    let claude = sb.home.join(".claude/CLAUDE.md");
    let skill = sb.home.join(".codex/skills").join(SKILL);
    fs::create_dir_all(skill.parent().ok_or("missing parent")?)?;
    let custom_table = table("my table");
    let custom_directive = directive("my directive");
    fs::write(
        &codex,
        format!("Private prose\n{custom_table}\n{custom_directive}\n"),
    )?;
    fs::write(&claude, &custom_table)?;
    fs::write(&skill, CUSTOM_SKILL)?;
    let opts = sb.options();
    let diagnostic = conflict(&opts)?;
    let entries = diagnostic["conflicts"]
        .as_array()
        .ok_or("missing conflicts")?;
    assert_eq!(entries.len(), 4);
    for (path, block) in [
        (&codex, "orchestrator-directive"),
        (&codex, "subagents-table"),
        (&claude, "subagents-table"),
        (&skill, "routing-skill"),
    ] {
        assert!(
            entries
                .iter()
                .any(|item| item["path"] == path.to_string_lossy().as_ref()
                    && item["block"] == block)
        );
    }
    assert!(!sb.hub.join(STATE).exists());
    assert!(run_sync(&sb.options().with_check_only(true).with_adopt_custom(true))?.drifted);
    assert!(!sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME).exists());
    let report = run_sync(&sb.options().with_adopt_custom(true))?;
    for (name, expected) in [
        (CUSTOM_SUBAGENTS_TABLE_FILENAME, custom_table.as_str()),
        (CUSTOM_DIRECTIVE_FILENAME, custom_directive.as_str()),
        (CUSTOM_ROUTING_SKILL_FILENAME, CUSTOM_SKILL),
    ] {
        let snap = read_file_snapshot(&sb.hub.join(name))?;
        assert_eq!(snap.text, expected);
        #[cfg(unix)]
        assert_eq!(snap.mode, Some(0o600));
    }
    for item in report.targets {
        let text = fs::read_to_string(&item.path)?;
        match item.kind {
            TargetKind::GlobalAgentsMd | TargetKind::HostRuleFile | TargetKind::AgyRuleFile => {
                assert!(text.contains(&custom_table) && text.contains(&custom_directive));
                assert_eq!(text.contains("Private prose"), item.path == codex);
            }
            TargetKind::ActiveOrchestrationMode => assert!(text.contains(&custom_directive)),
            TargetKind::RoutingSkill => assert_eq!(text, CUSTOM_SKILL),
            _ => {}
        }
    }
    let state = read_file_snapshot(&sb.hub.join(STATE))?;
    #[cfg(unix)]
    assert_eq!(state.mode, Some(0o600));
    assert!(!state.text.contains("my directive"));
    assert_eq!(run_sync(&opts)?.updated_count, 0);
    assert_eq!(state, read_file_snapshot(&sb.hub.join(STATE))?);
    Ok(())
}

#[test]
fn disagreement_aborts_all_adoptions_then_force_replaces_edits() -> TestResult {
    let sb = setup("adoption-conflict");
    let opts = sb.options();
    run_sync(&opts)?;
    let codex = sb.home.join(".codex/AGENTS.md");
    let claude = sb.home.join(".claude/CLAUDE.md");
    let original = fs::read_to_string(&codex)?;
    let state = read_file_snapshot(&sb.hub.join(STATE))?;
    fs::write(
        &codex,
        format!("{}\n{}", table("one"), directive("also edited")),
    )?;
    fs::write(&claude, table("two"))?;
    let diagnostic = conflict(&sb.options().with_adopt_custom(true))?;
    let entries = diagnostic["conflicts"]
        .as_array()
        .ok_or("missing conflicts")?;
    assert_eq!(entries.len(), 2);
    for path in [&codex, &claude] {
        assert!(
            entries
                .iter()
                .any(|item| item["path"] == path.to_string_lossy().as_ref()
                    && item["block"] == "subagents-table"
                    && item["divergent"] == true)
        );
    }
    assert!(!sb.hub.join(CUSTOM_DIRECTIVE_FILENAME).exists());
    assert!(!sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME).exists());
    assert_eq!(state, read_file_snapshot(&sb.hub.join(STATE))?);
    run_sync(&sb.options().with_force(true))?;
    for path in [codex, claude] {
        let text = fs::read_to_string(path)?;
        assert!(text.contains("| explorer |"));
        assert!(text.contains(SUBAGENT_STOP_HEADER));
        assert!(!text.contains("also edited"));
    }
    assert_eq!(
        original,
        fs::read_to_string(sb.hub.join("global-AGENTS.md"))?
    );
    assert!(!run_sync(&opts.with_check_only(true))?.drifted);
    Ok(())
}

#[test]
fn first_run_matches_defaults_then_saved_hashes_allow_config_updates() -> TestResult {
    let sb = setup("state-upgrade");
    let opts = sb.options();
    run_sync(&opts)?;
    let state = sb.hub.join(STATE);
    fs::remove_file(&state)?;
    assert_eq!(run_sync(&opts)?.updated_count, 0);
    let before = read_file_snapshot(&state)?;
    let config = sb.hub.join(SUBAGENTS_FILENAME);
    fs::write(
        &config,
        fs::read_to_string(&config)?.replace("muse-ember-1.1", "changed-model"),
    )?;
    fs::write(
        sb.hub.join(ORCHESTRATION_CONFIG_FILENAME),
        r#"{"policyVersion":2,"swarmMode":"on"}"#,
    )?;
    run_sync(&opts)?;
    assert_ne!(before.sha256, read_file_snapshot(&state)?.sha256);
    let codex = sb.home.join(".codex/AGENTS.md");
    let text = fs::read_to_string(&codex)?;
    assert!(text.contains("changed-model") && text.contains("（ON）"));
    fs::write(&codex, text.replace("changed-model", "written-by-user"))?;
    let diagnostic = conflict(&opts)?;
    assert_eq!(diagnostic["conflicts"][0]["block"], "subagents-table");
    Ok(())
}

#[test]
fn invalid_adoption_and_failed_state_publish_leave_no_partial_changes() -> TestResult {
    let sb = setup("adopt-rollback");
    let opts = sb.options().with_adopt_custom(true);
    let claude = sb.home.join(".claude/CLAUDE.md");
    let skill = sb.home.join(".claude/skills").join(SKILL);
    fs::create_dir_all(skill.parent().ok_or("missing parent")?)?;
    fs::write(
        &claude,
        table(&"x".repeat(MAX_CUSTOM_TEMPLATE_BYTES as usize)),
    )?;
    assert!(matches!(run_sync(&opts), Err(T3Error::FileTooLarge { .. })));
    let edited = table("keep me");
    fs::write(&claude, &edited)?;
    fs::write(
        &skill,
        CUSTOM_SKILL.replace(ROUTING_SKILL_NAME, "wrong-name"),
    )?;
    assert!(run_sync(&opts).is_err());
    assert!(!sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME).exists());
    fs::remove_file(&skill)?;
    let state = sb.hub.join(STATE);
    let result = run_sync_with_hooks(
        &opts,
        |_, _| Ok(()),
        |path, _| {
            if path == state {
                return Err(T3Error::Other("injected state failure".to_owned()));
            }
            Ok(())
        },
    );
    assert!(result.is_err_and(|e| e.to_string().contains("injected state failure")));
    assert!(!state.exists());
    assert_eq!(fs::read_to_string(&claude)?, edited);
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    assert!(!sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME).exists());
    assert!(!skill.exists());
    Ok(())
}

#[test]
fn removing_a_discovered_skill_root_during_sync_never_recreates_it() -> TestResult {
    let sb = setup("root-disappeared");
    let root = sb.home.join(".codex/skills");
    fs::create_dir_all(&root)?;
    let skill = root.join(SKILL);
    let result = run_sync_with_hook(&sb.options(), |path, _| {
        if path == skill {
            fs::remove_dir(&root)?;
        }
        Ok(())
    });
    assert!(result.is_err());
    assert!(!root.exists());
    assert!(!sb.hub.join(STATE).exists());
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    Ok(())
}

#[test]
fn existing_templates_win_and_unmanaged_skills_cannot_be_forced_or_adopted() -> TestResult {
    let sb = setup("existing-templates");
    let skill = sb.home.join(".gemini/config/skills").join(SKILL);
    fs::create_dir_all(skill.parent().ok_or("missing parent")?)?;
    let unmanaged = CUSTOM_SKILL.replace("managed: true", "managed: false");
    fs::write(&skill, &unmanaged)?;
    let source = sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME);
    fs::write(&source, "configured")?;
    let rules = sb.home.join(".codex/AGENTS.md");
    for opts in [
        sb.options().with_force(true),
        sb.options().with_adopt_custom(true),
    ] {
        fs::write(&rules, table("local change"))?;
        let report = run_sync(&opts)?;
        assert!(
            report
                .targets
                .iter()
                .any(|target| target.path == skill && target.skipped_unmanaged)
        );
        assert_eq!(fs::read_to_string(&skill)?, unmanaged);
        assert!(!sb.hub.join(CUSTOM_ROUTING_SKILL_FILENAME).exists());
        assert_eq!(fs::read_to_string(&source)?, "configured");
        assert!(fs::read_to_string(&rules)?.contains(&table("configured")));
    }
    Ok(())
}

#[test]
fn concurrent_template_creation_is_preserved_and_state_race_rolls_back_hosts() -> TestResult {
    let sb = setup("template-cas");
    let opts = sb.options().with_adopt_custom(true);
    let template = sb.hub.join(CUSTOM_SUBAGENTS_TABLE_FILENAME);
    let rules = sb.home.join(".codex/AGENTS.md");
    let edited = table("my change");
    fs::write(&rules, &edited)?;
    let res = run_sync_with_hook(&opts, |path, _| {
        if path == template {
            fs::write(path, "external edit")?;
        }
        Ok(())
    });
    assert!(res.is_err_and(|e| e.to_string().contains("CAS conflict")));
    assert_eq!(fs::read_to_string(&template)?, "external edit");
    assert_eq!(fs::read_to_string(&rules)?, edited);
    fs::remove_file(&template)?;
    let state = sb.hub.join(STATE);
    let res = run_sync_with_hook(&opts, |path, _| {
        if path == state {
            fs::write(path, "external state")?;
        }
        Ok(())
    });
    assert!(res.is_err_and(|e| e.to_string().contains("CAS conflict")));
    assert_eq!(fs::read_to_string(&state)?, "external state");
    assert_eq!(fs::read_to_string(&rules)?, edited);
    assert!(!template.exists());
    assert!(!sb.hub.join("global-AGENTS.md").exists());
    assert!(run_sync(&opts).is_err_and(|e| e.to_string().contains("invalid sync-state.json")));
    Ok(())
}
