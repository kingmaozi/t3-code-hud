//! Protocol contract export CLI (`t3-hub protocol export-ts | export-schema`).

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use t3_core::SafePathGuard;
use t3_protocol::ts_export::{export_json_schema, export_typescript};

const MAX_PROTOCOL_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportKind {
    TypeScript,
    JsonSchema,
}

#[derive(Debug, PartialEq, Eq)]
enum ExportTarget {
    Stdout,
    WriteFile(PathBuf),
    CheckFile(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
enum ProtocolCliArgs {
    Help,
    Export {
        kind: ExportKind,
        target: ExportTarget,
    },
}

fn next_flag_value(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    let val = args
        .get(*idx)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    if val.trim().is_empty() {
        return Err(format!("empty value for {flag}"));
    }
    if val.starts_with("--") || val == "-h" {
        return Err(format!("missing value for {flag}: got flag \"{val}\""));
    }
    Ok(val.clone())
}

fn parse_export_args(kind: ExportKind, args: &[String]) -> Result<ProtocolCliArgs, String> {
    let mut out_path: Option<PathBuf> = None;
    let mut check_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => out_path = Some(PathBuf::from(next_flag_value(args, &mut i, "--out")?)),
            "--check" => {
                check_path = Some(PathBuf::from(next_flag_value(args, &mut i, "--check")?));
            }
            "--help" | "-h" => return Ok(ProtocolCliArgs::Help),
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let target = match (out_path, check_path) {
        (Some(_), Some(_)) => return Err("--out and --check cannot be used together".to_owned()),
        (Some(p), None) => ExportTarget::WriteFile(p),
        (None, Some(p)) => ExportTarget::CheckFile(p),
        (None, None) => ExportTarget::Stdout,
    };
    Ok(ProtocolCliArgs::Export { kind, target })
}

fn is_directory_like_path(raw: &[u8]) -> bool {
    raw == b"."
        || raw == b".."
        || raw.ends_with(b"/")
        || raw.ends_with(b"\\")
        || raw.ends_with(b"/.")
        || raw.ends_with(b"\\.")
        || raw.ends_with(b"/..")
        || raw.ends_with(b"\\..")
}

fn resolve_safe_target(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let raw = path.as_os_str();
    let raw_bytes = raw.as_encoded_bytes();
    if raw.is_empty() || raw_bytes.contains(&0) {
        return Err("target path must be non-empty and NUL-free".to_owned());
    }
    if is_directory_like_path(raw_bytes) {
        return Err(format!(
            "target path must be a file path, not a directory-like path: {}",
            path.display()
        ));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!(
            "target path must not contain '..': {}",
            path.display()
        ));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .and_then(fs::canonicalize)
            .map_err(|e| format!("failed to resolve cwd: {e}"))?
            .join(path)
    };
    let parent = abs
        .parent()
        .ok_or_else(|| "target path missing parent".to_owned())?;
    let name = abs
        .file_name()
        .ok_or_else(|| "target path missing filename".to_owned())?;
    Ok((parent.to_path_buf(), PathBuf::from(name)))
}

fn render_payload(kind: ExportKind) -> Result<String, String> {
    match kind {
        ExportKind::TypeScript => Ok(export_typescript()),
        ExportKind::JsonSchema => {
            let mut text = serde_json::to_string_pretty(&export_json_schema())
                .map_err(|e| format!("failed to serialize JSON schema: {e}"))?;
            text.push('\n');
            Ok(text)
        }
    }
}

fn write_atomic_no_symlink(path: &Path, content: &str) -> Result<(), String> {
    let (parent, file_name) = resolve_safe_target(path)?;
    let guard = SafePathGuard::open_or_create_dir_no_follow(&parent)
        .map_err(|e| format!("unsafe target directory: {e}"))?;
    guard
        .write_atomic_private(&file_name, content.as_bytes(), 0o644)
        .map_err(|e| format!("failed to atomically write {}: {e}", path.display()))
}

fn check_file_no_drift(path: &Path, expected: &str) -> Result<bool, String> {
    let (parent, file_name) = resolve_safe_target(path)?;
    let guard = SafePathGuard::open_existing_dir_no_follow(&parent)
        .map_err(|e| format!("unsafe check directory: {e}"))?;
    let actual = guard
        .read_regular_limited(&file_name, MAX_PROTOCOL_FILE_BYTES)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    Ok(actual == expected.as_bytes())
}

fn print_protocol_help() {
    println!(
        "Usage:\n  t3-hub protocol export-ts [--out <path> | --check <path>]\n  t3-hub protocol export-schema [--out <path> | --check <path>]"
    );
}

/// Entrypoint for `t3-hub protocol <export-ts|export-schema> [flags]`.
pub fn run_protocol_cmd(args: &[String]) -> ExitCode {
    let kind = match args.first().map(String::as_str) {
        Some("export-ts") => ExportKind::TypeScript,
        Some("export-schema") => ExportKind::JsonSchema,
        Some("--help" | "-h") => {
            print_protocol_help();
            return ExitCode::SUCCESS;
        }
        None => {
            eprintln!("t3-hub protocol: missing subcommand (expected export-ts|export-schema)");
            return ExitCode::from(2);
        }
        Some(other) => {
            eprintln!("t3-hub protocol: unknown subcommand: {other}");
            return ExitCode::from(2);
        }
    };
    let (kind, target) = match parse_export_args(kind, &args[1..]) {
        Ok(ProtocolCliArgs::Help) => {
            print_protocol_help();
            return ExitCode::SUCCESS;
        }
        Ok(ProtocolCliArgs::Export { kind, target }) => (kind, target),
        Err(err) => {
            eprintln!("t3-hub protocol: {err}");
            return ExitCode::from(2);
        }
    };
    let content = match render_payload(kind) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("t3-hub protocol: {err}");
            return ExitCode::from(1);
        }
    };
    let res = match target {
        ExportTarget::Stdout => io::stdout()
            .lock()
            .write_all(content.as_bytes())
            .map_err(|e| format!("failed to write stdout: {e}")),
        ExportTarget::WriteFile(path) => write_atomic_no_symlink(&path, &content),
        ExportTarget::CheckFile(path) => match check_file_no_drift(&path, &content) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "drift detected in {}; regenerate with --out",
                path.display()
            )),
            Err(e) => Err(e),
        },
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("t3-hub protocol: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Result<Self, io::Error> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("t3-proto-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn protocol_export_writes_atomically_checks_drift_and_rejects_symlinks()
    -> Result<(), Box<dyn std::error::Error>> {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(
            parse_export_args(ExportKind::TypeScript, &s(&["--out", "a", "--check", "b"])).is_err()
        );
        assert!(parse_export_args(ExportKind::TypeScript, &s(&["--out", "--check"])).is_err());
        let dir = TempDir::new("export")?;
        let ts_path = dir.0.join("hud-protocol.d.ts");
        let ts_content = render_payload(ExportKind::TypeScript).map_err(io::Error::other)?;
        write_atomic_no_symlink(&ts_path, &ts_content).map_err(io::Error::other)?;
        assert!(check_file_no_drift(&ts_path, &ts_content).map_err(io::Error::other)?);
        fs::write(&ts_path, "// drifted\n")?;
        assert!(!check_file_no_drift(&ts_path, &ts_content).map_err(io::Error::other)?);
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_path = dir.0.join("sym.d.ts");
            symlink(&ts_path, &sym_path)?;
            assert!(write_atomic_no_symlink(&sym_path, &ts_content).is_err());
            assert!(check_file_no_drift(&sym_path, &ts_content).is_err());
        }
        Ok(())
    }

    #[test]
    fn protocol_rejects_directory_like_targets_for_out_and_check_without_writing()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("dirlike")?;
        let ts_content = render_payload(ExportKind::TypeScript).map_err(io::Error::other)?;
        let schema_content = render_payload(ExportKind::JsonSchema).map_err(io::Error::other)?;

        let existing_ts = dir.0.join("foo.ts");
        let existing_schema = dir.0.join("foo.schema.json");
        let sentinel_ts = dir.0.join("guard.ts");
        let sentinel_body = "// sentinel must remain untouched\n";
        fs::write(&existing_ts, &ts_content)?;
        fs::write(&existing_schema, &schema_content)?;
        fs::write(&sentinel_ts, sentinel_body)?;

        let existing_ts_str = existing_ts.to_string_lossy().into_owned();
        let existing_schema_str = existing_schema.to_string_lossy().into_owned();
        let sentinel_ts_str = sentinel_ts.to_string_lossy().into_owned();
        let fresh_ts_str = dir.0.join("fresh.ts").to_string_lossy().into_owned();
        let fresh_schema_str = dir
            .0
            .join("fresh.schema.json")
            .to_string_lossy()
            .into_owned();

        // Sanity baseline: valid file paths pass --check.
        assert_eq!(
            run_protocol_cmd(&[
                "export-ts".to_owned(),
                "--check".to_owned(),
                existing_ts_str.clone(),
            ]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            run_protocol_cmd(&[
                "export-schema".to_owned(),
                "--check".to_owned(),
                existing_schema_str.clone(),
            ]),
            ExitCode::SUCCESS
        );

        let dir_suffixes = ["/", "\\", "/.", "/./", "/./.", "\\.", "/..", "\\.."];
        let standalone_dirs = [".", "..", "/", "\\"];

        // --check must return non-zero for every directory-like form, even when the underlying file exists and matches.
        for suffix in dir_suffixes {
            let ts_arg = format!("{existing_ts_str}{suffix}");
            assert_ne!(
                run_protocol_cmd(&["export-ts".to_owned(), "--check".to_owned(), ts_arg.clone()]),
                ExitCode::SUCCESS,
                "export-ts --check must reject directory-like path: {ts_arg}"
            );
            let schema_arg = format!("{existing_schema_str}{suffix}");
            assert_ne!(
                run_protocol_cmd(&[
                    "export-schema".to_owned(),
                    "--check".to_owned(),
                    schema_arg.clone(),
                ]),
                ExitCode::SUCCESS,
                "export-schema --check must reject directory-like path: {schema_arg}"
            );
        }
        for bare in standalone_dirs {
            assert_ne!(
                run_protocol_cmd(&[
                    "export-ts".to_owned(),
                    "--check".to_owned(),
                    bare.to_owned(),
                ]),
                ExitCode::SUCCESS,
                "export-ts --check must reject standalone directory path: {bare}"
            );
        }

        // --out must return non-zero and perform zero writes (neither overwriting guard.ts nor creating fresh.*).
        let mut entries_before: Vec<_> = fs::read_dir(&dir.0)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|e| e.file_name())
            .collect();
        entries_before.sort();

        for suffix in dir_suffixes {
            let guard_arg = format!("{sentinel_ts_str}{suffix}");
            assert_ne!(
                run_protocol_cmd(&[
                    "export-ts".to_owned(),
                    "--out".to_owned(),
                    guard_arg.clone()
                ]),
                ExitCode::SUCCESS,
                "export-ts --out must reject directory-like path: {guard_arg}"
            );
            let fresh_ts_arg = format!("{fresh_ts_str}{suffix}");
            assert_ne!(
                run_protocol_cmd(&[
                    "export-ts".to_owned(),
                    "--out".to_owned(),
                    fresh_ts_arg.clone(),
                ]),
                ExitCode::SUCCESS,
                "export-ts --out must reject directory-like path: {fresh_ts_arg}"
            );
            let fresh_schema_arg = format!("{fresh_schema_str}{suffix}");
            assert_ne!(
                run_protocol_cmd(&[
                    "export-schema".to_owned(),
                    "--out".to_owned(),
                    fresh_schema_arg.clone(),
                ]),
                ExitCode::SUCCESS,
                "export-schema --out must reject directory-like path: {fresh_schema_arg}"
            );
        }
        for bare in standalone_dirs {
            assert_ne!(
                run_protocol_cmd(&["export-ts".to_owned(), "--out".to_owned(), bare.to_owned()]),
                ExitCode::SUCCESS,
                "export-ts --out must reject standalone directory path: {bare}"
            );
        }

        // Verify zero file writes occurred.
        assert_eq!(fs::read_to_string(&sentinel_ts)?, sentinel_body);
        assert!(!Path::new(&fresh_ts_str).exists());
        assert!(!Path::new(&fresh_schema_str).exists());
        let mut entries_after: Vec<_> = fs::read_dir(&dir.0)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|e| e.file_name())
            .collect();
        entries_after.sort();
        assert_eq!(entries_before, entries_after);
        Ok(())
    }
}
