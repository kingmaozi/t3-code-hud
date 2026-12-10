//! Parallel Git subprocess collection, combined `--raw --numstat -p -U10`
//! parsing, and zero-subprocess `.git/HEAD` fast path.

use super::scan::{decode_git_quoted_path, is_safe_package_json_pair};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Debug, Default, Clone)]
pub struct FileEntryMeta {
    pub statuses: HashSet<char>,
    pub old_paths: HashSet<String>,
    pub sources: HashSet<&'static str>,
}

#[derive(Debug, Default, Clone)]
pub struct NumstatEntry {
    pub added: usize,
    pub removed: usize,
    pub old_paths: HashSet<String>,
}

pub struct RevParseInfo {
    pub root: PathBuf,
    pub head_sha: String,
    pub base_ref: String,
    pub base_sha: String,
    pub has_base: bool,
}

pub struct GitWaveOutputs {
    pub staged_combined: String,
    pub base_combined: String,
    pub worktree_raw_numstat: String,
    pub ls_files_stage_z: String,
    pub ls_files_others_z: String,
    pub origin_urls_raw: String,
}

fn resolve_git_bin() -> &'static Path {
    static GIT_BIN: OnceLock<PathBuf> = OnceLock::new();
    GIT_BIN
        .get_or_init(|| {
            let mut found_in_path: Option<PathBuf> = None;
            if let Some(paths) = env::var_os("PATH") {
                for dir in env::split_paths(&paths) {
                    let candidate = dir.join("git");
                    if candidate.is_file() {
                        found_in_path = Some(candidate);
                        break;
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                let is_apple_shim = found_in_path
                    .as_deref()
                    .is_some_and(|p| p == Path::new("/usr/bin/git"));
                if is_apple_shim {
                    if let Ok(dev_dir) = env::var("DEVELOPER_DIR") {
                        let p = PathBuf::from(dev_dir).join("usr/bin/git");
                        if p.is_file() {
                            return p;
                        }
                    }
                    for direct in [
                        "/Library/Developer/CommandLineTools/usr/bin/git",
                        "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
                    ] {
                        let p = PathBuf::from(direct);
                        if p.is_file() {
                            return p;
                        }
                    }
                }
            }
            found_in_path.unwrap_or_else(|| PathBuf::from("git"))
        })
        .as_path()
}

pub fn run_git(cwd: &Path, args: &[&str], allow_fail: bool) -> Result<String, String> {
    let output = Command::new(resolve_git_bin())
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("failed to execute git: {err}"))?;

    if !output.status.success() {
        if allow_fail {
            return Ok(String::new());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn is_safe_package_json_change(
    root: &Path,
    base_ref: &str,
    has_base: bool,
    p: &str,
    meta: &FileEntryMeta,
    abs: &Path,
) -> bool {
    if !has_base {
        return false;
    }
    if meta
        .statuses
        .iter()
        .any(|s| matches!(s, '?' | 'A' | 'D' | 'R' | 'C'))
    {
        return false;
    }
    let spec = format!("{base_ref}:{p}");
    let base_text = run_git(root, &["show", &spec], true).unwrap_or_default();
    if base_text.is_empty() {
        return false;
    }
    let Ok(work_text) = fs::read_to_string(abs) else {
        return false;
    };
    if !is_safe_package_json_pair(&base_text, &work_text) {
        return false;
    }
    if meta.sources.contains("staged") {
        let idx_spec = format!(":{p}");
        let idx_text = run_git(root, &["show", &idx_spec], true).unwrap_or_default();
        if !is_safe_package_json_pair(&base_text, &idx_text) {
            return false;
        }
    }
    true
}

fn unquote_git_path(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        decode_git_quoted_path(raw)
    } else {
        raw.to_owned()
    }
}

/// Parses combined `git diff --raw --numstat -p -U10` output into:
/// - `entries` (status/oldPaths/sources)
/// - `numstat` map
/// - `binary_paths`
/// - exact `-U10` unified patch string slice
pub fn parse_combined_diff<'a>(
    combined: &'a str,
    entries: &mut HashMap<String, FileEntryMeta>,
    source_tag: &'static str,
    binary_paths: &mut HashSet<String>,
) -> (HashMap<String, NumstatEntry>, &'a str) {
    let mut per_file: HashMap<String, NumstatEntry> = HashMap::new();
    if combined.is_empty() {
        return (per_file, "");
    }

    let mut raw_pairs: Vec<(Option<String>, String)> = Vec::new();
    let mut pos = 0usize;
    let bytes = combined.as_bytes();

    // Section 1: `--raw` lines, each starting with `:`
    while pos < bytes.len() && bytes[pos] == b':' {
        let line_end = combined[pos..]
            .find('\n')
            .map_or(bytes.len(), |rel| pos + rel);
        let line = &combined[pos..line_end];
        pos = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };

        let Some(first_tab) = line.find('\t') else {
            continue;
        };
        let meta_part = &line[..first_tab];
        let paths_part = &line[first_tab + 1..];
        let status = meta_part.rsplit(' ').next().unwrap_or("");
        let (old_path, new_path) = if status.starts_with('R') || status.starts_with('C') {
            if let Some((op, np)) = paths_part.split_once('\t') {
                (Some(unquote_git_path(op)), unquote_git_path(np))
            } else {
                (None, unquote_git_path(paths_part))
            }
        } else {
            (None, unquote_git_path(paths_part))
        };

        if !new_path.is_empty()
            && let Some(st_ch) = status.chars().next()
        {
            let prev = entries.entry(new_path.clone()).or_default();
            prev.statuses.insert(st_ch);
            if let Some(op) = old_path.as_ref()
                && !op.is_empty()
            {
                prev.old_paths.insert(op.clone());
            }
            prev.sources.insert(source_tag);
        }
        raw_pairs.push((old_path, new_path));
    }

    // Section 2: `--numstat` lines (1-to-1 with `--raw` lines until blank line or EOF)
    let mut numstat_idx = 0usize;
    while pos < bytes.len() {
        let line_end = combined[pos..]
            .find('\n')
            .map_or(bytes.len(), |rel| pos + rel);
        let line = &combined[pos..line_end];
        pos = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };

        if line.is_empty() {
            break;
        }
        let Some(t1) = line.find('\t') else {
            continue;
        };
        let Some(t2_rel) = line[t1 + 1..].find('\t') else {
            continue;
        };
        let t2 = t1 + 1 + t2_rel;
        let a = &line[..t1];
        let r = &line[t1 + 1..t2];
        let raw_p = &line[t2 + 1..];

        let (old_path, file_path) = if let Some((op, np)) = raw_pairs.get(numstat_idx) {
            (op.clone(), np.clone())
        } else {
            (None, unquote_git_path(raw_p))
        };
        numstat_idx += 1;

        if file_path.is_empty() {
            continue;
        }
        if a == "-" || r == "-" {
            binary_paths.insert(file_path);
        } else {
            let prev = per_file.entry(file_path).or_default();
            prev.added += a.parse::<usize>().unwrap_or(0);
            prev.removed += r.parse::<usize>().unwrap_or(0);
            if let Some(op) = old_path
                && !op.is_empty()
            {
                prev.old_paths.insert(op);
            }
        }
    }

    // Section 3: exact `-U10` unified patch
    let patch = &combined[pos..];
    (per_file, patch)
}

pub fn parse_raw_and_numstat_z(
    raw: &str,
    entries: &mut HashMap<String, FileEntryMeta>,
    source_tag: &'static str,
    binary_paths: &mut HashSet<String>,
) -> HashMap<String, NumstatEntry> {
    let mut per_file: HashMap<String, NumstatEntry> = HashMap::new();
    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut i = 0;

    while i < tokens.len() {
        let tok = tokens[i];
        if tok.is_empty() {
            i += 1;
            continue;
        }
        if tok.starts_with(':') {
            let status = tok.rsplit(' ').next().unwrap_or("");
            let (old_path, new_path) = if status.starts_with('R') || status.starts_with('C') {
                let old_p = tokens.get(i + 1).copied().unwrap_or("");
                let new_p = tokens.get(i + 2).copied().unwrap_or("");
                i += 3;
                (Some(old_p), new_p)
            } else {
                let new_p = tokens.get(i + 1).copied().unwrap_or("");
                i += 2;
                (None, new_p)
            };
            if !new_path.is_empty()
                && let Some(st_ch) = status.chars().next()
            {
                let prev = entries.entry(new_path.to_owned()).or_default();
                prev.statuses.insert(st_ch);
                if let Some(op) = old_path
                    && !op.is_empty()
                {
                    prev.old_paths.insert(op.to_owned());
                }
                prev.sources.insert(source_tag);
            }
            continue;
        }

        let Some(t1) = tok.find('\t') else {
            i += 1;
            continue;
        };
        let Some(t2_rel) = tok[t1 + 1..].find('\t') else {
            i += 1;
            continue;
        };
        let t2 = t1 + 1 + t2_rel;
        let a = &tok[..t1];
        let r = &tok[t1 + 1..t2];
        let p1 = &tok[t2 + 1..];

        let (file_path, old_path) = if p1.is_empty() {
            let old_p = tokens.get(i + 1).copied().unwrap_or("");
            let new_p = tokens.get(i + 2).copied().unwrap_or("");
            i += 3;
            let fp = if !new_p.is_empty() { new_p } else { old_p };
            (fp, if old_p.is_empty() { None } else { Some(old_p) })
        } else {
            i += 1;
            (p1, None)
        };

        if file_path.is_empty() {
            continue;
        }
        if a == "-" || r == "-" {
            binary_paths.insert(file_path.to_owned());
        } else {
            let prev = per_file.entry(file_path.to_owned()).or_default();
            prev.added += a.parse::<usize>().unwrap_or(0);
            prev.removed += r.parse::<usize>().unwrap_or(0);
            if let Some(op) = old_path {
                prev.old_paths.insert(op.to_owned());
            }
        }
    }

    per_file
}

fn is_valid_git_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Zero-subprocess fast path for resolving `root` and `HEAD` in a standard repository.
fn try_resolve_head_fast(cwd: &Path) -> Option<RevParseInfo> {
    if env::var_os("GIT_DIR").is_some() || env::var_os("GIT_WORK_TREE").is_some() {
        return None;
    }
    let canon = fs::canonicalize(cwd).ok()?;
    if canon.components().any(|c| c.as_os_str() == ".git") {
        return None;
    }
    let mut cur: Option<&Path> = Some(canon.as_path());
    while let Some(dir) = cur {
        let dot_git = dir.join(".git");
        if dot_git.exists() {
            if !dot_git.is_dir() {
                return None;
            }
            let head_raw = fs::read_to_string(dot_git.join("HEAD")).ok()?;
            let head_trim = head_raw.trim();
            let sha = if let Some(ref_rest) = head_trim.strip_prefix("ref:") {
                let ref_name = ref_rest.trim();
                if ref_name.is_empty() || ref_name.contains("..") || ref_name.starts_with('/') {
                    return None;
                }
                let ref_val = fs::read_to_string(dot_git.join(ref_name)).ok()?;
                let s = ref_val.trim();
                if !is_valid_git_sha(s) {
                    return None;
                }
                s.to_owned()
            } else if is_valid_git_sha(head_trim) {
                head_trim.to_owned()
            } else {
                return None;
            };
            return Some(RevParseInfo {
                root: dir.to_path_buf(),
                base_ref: "HEAD".to_owned(),
                base_sha: sha.clone(),
                head_sha: sha,
                has_base: true,
            });
        }
        cur = dir.parent();
    }
    None
}

fn resolve_rev_parse(cwd: &Path, base_opt: Option<&str>) -> Result<RevParseInfo, String> {
    let (root, head_sha, has_head) =
        if let Ok(out) = run_git(cwd, &["rev-parse", "--show-toplevel", "HEAD"], false) {
            let lines: Vec<&str> = out.lines().collect();
            if lines.len() >= 2 && is_valid_git_sha(lines[1].trim()) {
                (
                    PathBuf::from(lines[0].trim()),
                    lines[1].trim().to_owned(),
                    true,
                )
            } else {
                let root_str = run_git(cwd, &["rev-parse", "--show-toplevel"], false)?;
                let root = PathBuf::from(root_str.trim());
                let head_raw = run_git(&root, &["rev-parse", "--verify", "HEAD"], true)?;
                let head_trimmed = head_raw.trim();
                let has_head = is_valid_git_sha(head_trimmed);
                let head_sha = if has_head {
                    head_trimmed.to_owned()
                } else {
                    "NO_HEAD".to_owned()
                };
                (root, head_sha, has_head)
            }
        } else {
            let root_str = run_git(cwd, &["rev-parse", "--show-toplevel"], false)?;
            let root = PathBuf::from(root_str.trim());
            let head_raw = run_git(&root, &["rev-parse", "--verify", "HEAD"], true)?;
            let head_trimmed = head_raw.trim();
            let has_head = is_valid_git_sha(head_trimmed);
            let head_sha = if has_head {
                head_trimmed.to_owned()
            } else {
                "NO_HEAD".to_owned()
            };
            (root, head_sha, has_head)
        };

    if let Some(base) = base_opt {
        let base_spec = format!("{base}^{{commit}}");
        let resolved = run_git(
            &root,
            &["rev-parse", "--verify", "--end-of-options", &base_spec],
            true,
        )?;
        let resolved_trimmed = resolved.trim();
        if !is_valid_git_sha(resolved_trimmed) {
            return Err(format!(
                "INVALID_BASE: cannot resolve git commit ref \"{base}\""
            ));
        }
        Ok(RevParseInfo {
            root,
            head_sha,
            base_ref: base.to_owned(),
            base_sha: resolved_trimmed.to_owned(),
            has_base: true,
        })
    } else {
        Ok(RevParseInfo {
            root,
            base_ref: "HEAD".to_owned(),
            base_sha: head_sha.clone(),
            head_sha,
            has_base: has_head,
        })
    }
}

fn fetch_git_wave(
    root: &Path,
    explicit_base_sha: Option<&str>,
    resolved_base_sha: &str,
    has_base: bool,
    need_origin_url: bool,
) -> Result<GitWaveOutputs, String> {
    std::thread::scope(|scope| {
        let h_staged = scope.spawn(|| {
            if let Some(base_sha) = explicit_base_sha {
                run_git(
                    root,
                    &[
                        "diff",
                        "--cached",
                        base_sha,
                        "--raw",
                        "--numstat",
                        "-p",
                        "-U10",
                    ],
                    false,
                )
            } else {
                run_git(
                    root,
                    &["diff", "--cached", "--raw", "--numstat", "-p", "-U10"],
                    false,
                )
            }
        });
        let h_base = scope.spawn(|| {
            if has_base {
                run_git(
                    root,
                    &[
                        "diff",
                        resolved_base_sha,
                        "--raw",
                        "--numstat",
                        "-p",
                        "-U10",
                    ],
                    false,
                )
            } else {
                run_git(root, &["diff", "--raw", "--numstat", "-p", "-U10"], false)
            }
        });
        let h_wt = scope.spawn(|| run_git(root, &["diff", "--raw", "--numstat", "-z"], false));
        let h_ls_stage = scope.spawn(|| run_git(root, &["ls-files", "--stage", "-z"], false));
        let h_ls_others = scope.spawn(|| {
            run_git(
                root,
                &["ls-files", "--others", "--exclude-standard", "-z"],
                false,
            )
        });
        let h_origin = scope.spawn(|| {
            if need_origin_url {
                run_git(root, &["config", "--get-all", "remote.origin.url"], true)
            } else {
                Ok(String::new())
            }
        });

        let je = |_| "git worker thread panicked".to_owned();
        Ok(GitWaveOutputs {
            staged_combined: h_staged.join().map_err(je)??,
            base_combined: h_base.join().map_err(je)??,
            worktree_raw_numstat: h_wt.join().map_err(je)??,
            ls_files_stage_z: h_ls_stage.join().map_err(je)??,
            ls_files_others_z: h_ls_others.join().map_err(je)??,
            origin_urls_raw: h_origin.join().map_err(je)??,
        })
    })
}

pub fn fetch_all_git_data(
    cwd: &Path,
    base_opt: Option<&str>,
    need_origin_url: bool,
) -> Result<(RevParseInfo, GitWaveOutputs), String> {
    if base_opt.is_none()
        && let Some(rev) = try_resolve_head_fast(cwd)
    {
        let wave = fetch_git_wave(&rev.root, None, &rev.base_sha, true, need_origin_url)?;
        return Ok((rev, wave));
    }

    let rev = resolve_rev_parse(cwd, base_opt)?;
    let explicit_base_sha = base_opt.map(|_| rev.base_sha.as_str());
    let wave = fetch_git_wave(
        &rev.root,
        explicit_base_sha,
        &rev.base_sha,
        rev.has_base,
        need_origin_url,
    )?;
    Ok((rev, wave))
}
