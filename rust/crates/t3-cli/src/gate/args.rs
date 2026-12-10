//! CLI argument parser and validation for `t3-hub gate`.

use std::env;
use std::path::{Component, Path, PathBuf};

pub const ALLOWED_AUTHORS: &[&str] = &[
    "neon", "ember", "muse", "gpt", "sol", "terra", "codex", "ds", "deepseek", "tinsel",
    "opencode", "frontend",
];

#[derive(Debug, Clone, PartialEq)]
pub struct GateArgs {
    pub cwd: PathBuf,
    pub author: Option<String>,
    pub round: u64,
    pub is_final: bool,
    pub release: bool,
    pub no_fusion: bool,
    pub base: Option<String>,
    pub verify_hash: Option<String>,
    pub diff_out: Option<PathBuf>,
    pub log: bool,
    pub wall_sec: Option<f64>,
    pub rejects: Option<f64>,
    pub rereads: Option<f64>,
    pub task: String,
}

fn is_allowed_author(author: &str) -> bool {
    ALLOWED_AUTHORS.contains(&author)
}

fn is_bool_flag(name: &str) -> bool {
    matches!(name, "final" | "log" | "release" | "no-fusion")
}

fn is_value_flag(name: &str) -> bool {
    matches!(
        name,
        "cwd"
            | "author"
            | "round"
            | "base"
            | "verify-hash"
            | "diff-out"
            | "wall-sec"
            | "rejects"
            | "rereads"
            | "task"
    )
}

/// Lexically resolves `target` against `base` like Node's `path.resolve`,
/// without touching the filesystem or dereferencing symlinks.
pub fn lexical_resolve(base: &Path, target: &str) -> PathBuf {
    let target_path = Path::new(target);
    let combined = if target_path.is_absolute() {
        target_path.to_path_buf()
    } else {
        base.join(target_path)
    };

    let mut normalized = PathBuf::new();
    for comp in combined.components() {
        match comp {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Only pop if we haven't hit root.
                if normalized.file_name().is_some() {
                    normalized.pop();
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

/// Parses `--<flag>[=<val>]` matching JS `/^--([a-z-]+)(?:=(.*))?$/`.
/// Note that JS `.` does not match `\n` or `\r`.
fn split_flag_token(raw: &str) -> Option<(&str, Option<&str>)> {
    let rest = raw.strip_prefix("--")?;
    let (name, inline_val) = match rest.find('=') {
        Some(idx) => {
            let val = &rest[idx + 1..];
            if val.contains('\n') || val.contains('\r') {
                return None;
            }
            (&rest[..idx], Some(val))
        }
        None => (rest, None),
    };
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return None;
    }
    Some((name, inline_val))
}

fn parse_js_finite_number(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = trimmed.parse::<f64>().ok()?;
    if val.is_finite() { Some(val) } else { None }
}

pub fn parse_args(argv: &[String]) -> Result<GateArgs, String> {
    let process_cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    parse_args_with_cwd(argv, &process_cwd)
}

pub fn parse_args_with_cwd(argv: &[String], process_cwd: &Path) -> Result<GateArgs, String> {
    let mut args = GateArgs {
        cwd: process_cwd.to_path_buf(),
        author: None,
        round: 1,
        is_final: false,
        release: false,
        no_fusion: false,
        base: None,
        verify_hash: None,
        diff_out: None,
        log: false,
        wall_sec: None,
        rejects: None,
        rereads: None,
        task: String::new(),
    };

    let mut i = 0;
    while i < argv.len() {
        let raw = argv[i].as_str();
        let Some((name, inline_val)) = split_flag_token(raw) else {
            return Err(format!("INVALID_ARG: unexpected token \"{raw}\""));
        };

        if is_bool_flag(name) {
            let b_val = match inline_val {
                None => true,
                Some("true" | "1") => true,
                Some("false" | "0") => false,
                Some(other) => {
                    return Err(format!(
                        "INVALID_ARG: --{name} expects boolean, got \"{other}\""
                    ));
                }
            };
            match name {
                "final" => args.is_final = b_val,
                "release" => args.release = b_val,
                "no-fusion" => args.no_fusion = b_val,
                _ => args.log = b_val,
            }
            i += 1;
            continue;
        }

        if !is_value_flag(name) {
            return Err(format!("UNKNOWN_FLAG: --{name}"));
        }

        let val: &str = if let Some(v) = inline_val {
            v
        } else {
            if i + 1 >= argv.len() {
                return Err(format!("MISSING_VALUE: --{name} requires a value"));
            }
            i += 1;
            let next = argv[i].as_str();
            if next.starts_with("--") {
                return Err(format!(
                    "MISSING_VALUE: --{name} got flag \"{next}\" instead of value"
                ));
            }
            next
        };

        if name != "task" && val.trim().is_empty() {
            return Err(format!("EMPTY_VALUE: --{name} cannot be empty"));
        }

        match name {
            "cwd" => {
                args.cwd = lexical_resolve(process_cwd, val);
            }
            "base" => {
                args.base = Some(val.trim().to_owned());
            }
            "author" => {
                let normalized = val.trim().to_lowercase();
                if normalized == "coding" {
                    return Err(
                        "AMBIGUOUS_AUTHOR: \"--author coding\" is rejected because coding is dual-tier (Neon high / Sol high); pass the actual model explicitly: --author neon or --author gpt/--author sol"
                            .to_owned(),
                    );
                }
                if !is_allowed_author(&normalized) {
                    return Err(format!(
                        "INVALID_AUTHOR: \"{val}\" (allowed: {})",
                        ALLOWED_AUTHORS.join("|")
                    ));
                }
                args.author = Some(normalized);
            }
            "round" => {
                let Some(num) = parse_js_finite_number(val) else {
                    return Err(format!(
                        "INVALID_ROUND: \"{val}\" must be a positive integer"
                    ));
                };
                if num.fract() != 0.0 || num < 1.0 || num > (u64::MAX as f64) {
                    return Err(format!(
                        "INVALID_ROUND: \"{val}\" must be a positive integer"
                    ));
                }
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "validated finite integer >= 1.0 and <= u64::MAX"
                )]
                let round_u64 = num as u64;
                args.round = round_u64;
            }
            "verify-hash" => {
                args.verify_hash = Some(val.trim().to_owned());
            }
            "diff-out" => {
                args.diff_out = Some(lexical_resolve(process_cwd, val));
            }
            "wall-sec" => {
                let Some(num) = parse_js_finite_number(val) else {
                    return Err(format!("INVALID_NUMBER: --wall-sec=\"{val}\""));
                };
                args.wall_sec = Some(num);
            }
            "rejects" => {
                let Some(num) = parse_js_finite_number(val) else {
                    return Err(format!("INVALID_NUMBER: --rejects=\"{val}\""));
                };
                args.rejects = Some(num);
            }
            "rereads" => {
                let Some(num) = parse_js_finite_number(val) else {
                    return Err(format!("INVALID_NUMBER: --rereads=\"{val}\""));
                };
                args.rereads = Some(num);
            }
            "task" => {
                args.task = val.to_owned();
            }
            _ => {}
        }

        i += 1;
    }

    if args.author.is_none() && args.verify_hash.is_none() {
        return Err(format!(
            "MISSING_AUTHOR: --author <{}> is required unless --verify-hash is specified",
            ALLOWED_AUTHORS.join("|")
        ));
    }

    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn parses_standard_flags_and_inline_booleans() {
        let cwd = Path::new("/tmp/work");
        let parsed = parse_args_with_cwd(
            &s(&[
                "--author",
                "Neon",
                "--round=2",
                "--final=1",
                "--release=false",
                "--no-fusion",
                "--cwd",
                "sub/../repo",
                "--diff-out=out/patch.diff",
                "--wall-sec",
                "12.5",
                "--rejects=0",
                "--rereads",
                "3",
                "--task",
                "",
            ]),
            cwd,
        );
        assert!(parsed.is_ok());
        if let Ok(a) = parsed {
            assert_eq!(a.author.as_deref(), Some("neon"));
            assert_eq!(a.round, 2);
            assert!(a.is_final);
            assert!(!a.release);
            assert!(a.no_fusion);
            assert_eq!(a.cwd, PathBuf::from("/tmp/work/repo"));
            assert_eq!(a.diff_out, Some(PathBuf::from("/tmp/work/out/patch.diff")));
            assert_eq!(a.wall_sec, Some(12.5));
            assert_eq!(a.rejects, Some(0.0));
            assert_eq!(a.rereads, Some(3.0));
            assert_eq!(a.task, "");
        }
    }

    #[test]
    fn rejects_ambiguous_unknown_and_missing_author() {
        let cwd = Path::new("/tmp");
        assert_eq!(
            parse_args_with_cwd(&s(&["--author", "coding"]), cwd)
                .err()
                .map(|e| e.starts_with("AMBIGUOUS_AUTHOR:")),
            Some(true)
        );
        assert_eq!(
            parse_args_with_cwd(&s(&["--author", "neon", "--bogus"]), cwd).err(),
            Some("UNKNOWN_FLAG: --bogus".to_owned())
        );
        assert_eq!(
            parse_args_with_cwd(&s(&[]), cwd)
                .err()
                .map(|e| e.starts_with("MISSING_AUTHOR:")),
            Some(true)
        );
        assert_eq!(
            parse_args_with_cwd(&s(&["--author", "--round"]), cwd).err(),
            Some("MISSING_VALUE: --author got flag \"--round\" instead of value".to_owned())
        );
        assert!(parse_args_with_cwd(&s(&["--verify-hash", "abcdef0123456789"]), cwd).is_ok());
    }
}
