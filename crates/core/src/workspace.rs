//! Workspace guard: confines all file and git access to configured workspace roots.
//!
//! Every path received from a client is resolved (lexically normalized and
//! canonicalized, following symlinks) and must lie inside one of the registered
//! roots. This blocks `..` traversal, absolute-path escapes and symlink escapes.

use std::path::{Component, Path, PathBuf};

use agentbridge_protocol::{FileContent, FileEntry, FileListing, GitDiffView, GitStatusEntry};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::CoreError;

pub const MAX_DIFF_BYTES: usize = 256 * 1024;
const GIT_CAPTURE_LIMIT: usize = 4 * 1024 * 1024;
const GIT_META_LIMIT: usize = 64 * 1024;
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

struct CappedOutput {
    success: bool,
    bytes: Vec<u8>,
    truncated: bool,
}

#[derive(Debug, Clone)]
pub struct WorkspaceGuard {
    roots: Vec<PathBuf>,
}

impl WorkspaceGuard {
    pub fn new(roots: Vec<PathBuf>) -> Result<Self, CoreError> {
        if roots.is_empty() {
            return Err(CoreError::Workspace("no workspace roots configured".into()));
        }
        let mut canonical = Vec::new();
        for root in roots {
            let c = std::fs::canonicalize(&root).map_err(|e| {
                CoreError::Workspace(format!(
                    "workspace root {} is not accessible: {e}",
                    root.display()
                ))
            })?;
            if !c.is_dir() {
                return Err(CoreError::Workspace(format!(
                    "workspace root {} is not a directory",
                    root.display()
                )));
            }
            if !canonical.contains(&c) {
                canonical.push(c);
            }
        }
        Ok(Self { roots: canonical })
    }

    pub fn roots(&self) -> Vec<String> {
        self.roots
            .iter()
            .map(|r| r.to_string_lossy().to_string())
            .collect()
    }

    pub fn root_paths(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Resolve a client-supplied path (absolute, or relative to `base`) and ensure
    /// it stays inside a workspace root. Returns the canonical path.
    pub fn resolve(&self, path: &str, base: Option<&str>) -> Result<PathBuf, CoreError> {
        let trimmed = path.trim();
        let raw = if trimmed.is_empty() || trimmed == "." {
            base.map(PathBuf::from).unwrap_or_else(|| self.roots[0].clone())
        } else {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                p
            } else if let Some(b) = base {
                PathBuf::from(b).join(p)
            } else {
                self.roots[0].join(p)
            }
        };
        let normalized = lexical_normalize(&raw);

        // Canonicalize the deepest existing ancestor so symlinks cannot be used to escape.
        let mut existing = normalized.as_path();
        let mut suffix: Vec<std::ffi::OsString> = Vec::new();
        loop {
            if existing.exists() {
                break;
            }
            match (existing.file_name(), existing.parent()) {
                (Some(name), Some(parent)) => {
                    suffix.push(name.to_os_string());
                    existing = parent;
                }
                _ => break,
            }
        }
        let mut resolved = std::fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
        for part in suffix.into_iter().rev() {
            resolved.push(part);
        }

        if self.is_within_roots(&resolved) {
            Ok(resolved)
        } else {
            Err(CoreError::Forbidden(format!(
                "path `{}` is outside the configured workspace roots",
                path
            )))
        }
    }

    fn is_within_roots(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    /// Path relative to `base_dir` (or absolute when outside it), for display.
    pub fn display_path(base_dir: &Path, target: &Path) -> String {
        target
            .strip_prefix(base_dir)
            .map(|p| {
                let s = p.to_string_lossy().to_string();
                if s.is_empty() {
                    ".".into()
                } else {
                    s
                }
            })
            .unwrap_or_else(|_| target.to_string_lossy().to_string())
    }

    pub async fn list_dir(&self, path: &str, base: Option<&str>) -> Result<FileListing, CoreError> {
        let target = self.resolve(path, base)?;
        let base_dir = match base {
            Some(b) => self.resolve(b, None)?,
            None => self.roots[0].clone(),
        };
        let meta = tokio::fs::metadata(&target)
            .await
            .map_err(|e| CoreError::NotFound(format!("{}: {e}", target.display())))?;
        if !meta.is_dir() {
            return Err(CoreError::InvalidInput(format!("`{}` is not a directory", path)));
        }
        let mut rd = tokio::fs::read_dir(&target)
            .await
            .map_err(|e| CoreError::Workspace(format!("cannot read directory: {e}")))?;
        let mut entries = Vec::new();
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".git" {
                continue;
            }
            let full = entry.path();
            let meta = match tokio::fs::metadata(&full).await {
                Ok(m) => m,
                Err(_) => continue,
            };
            // Follow symlinks for metadata, but never expose entries that resolve outside the roots
            // (including symlinked files, whose size would otherwise leak).
            let canonical = std::fs::canonicalize(&full).unwrap_or_else(|_| full.clone());
            if !self.is_within_roots(&canonical) {
                continue;
            }
            entries.push(FileEntry {
                name,
                path: Self::display_path(&base_dir, &full),
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(FileListing {
            path: Self::display_path(&base_dir, &target),
            entries,
        })
    }

    /// Read a text file (capped at `max_bytes`). Binary files are rejected.
    pub async fn read_file(
        &self,
        path: &str,
        base: Option<&str>,
        max_bytes: usize,
    ) -> Result<FileContent, CoreError> {
        let target = self.resolve(path, base)?;
        let base_dir = match base {
            Some(b) => self.resolve(b, None)?,
            None => self.roots[0].clone(),
        };
        let meta = tokio::fs::metadata(&target)
            .await
            .map_err(|e| CoreError::NotFound(format!("{}: {e}", target.display())))?;
        if meta.is_dir() {
            return Err(CoreError::InvalidInput("path is a directory".into()));
        }
        let size = meta.len();
        let rel = Self::display_path(&base_dir, &target);
        // Read at most max_bytes + 1 bytes: enough to detect truncation without
        // pulling a multi-gigabyte log/artifact into memory just to return a
        // small preview.
        let mut file = tokio::fs::File::open(&target)
            .await
            .map_err(|e| CoreError::Workspace(format!("cannot read file: {e}")))?;
        let mut data = Vec::new();
        (&mut file)
            .take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut data)
            .await
            .map_err(|e| CoreError::Workspace(format!("cannot read file: {e}")))?;
        let truncated = data.len() > max_bytes;
        if truncated {
            data.truncate(max_bytes);
        }
        let content = decode_text_prefix(data, truncated)
            .ok_or_else(|| CoreError::InvalidInput("binary file cannot be displayed as text".into()))?;
        Ok(FileContent {
            path: rel,
            size,
            truncated,
            content,
        })
    }

    /// Collect git branch, porcelain status and working-tree diff for a repository directory.
    pub async fn git_overview(&self, dir: &str) -> Result<GitDiffView, CoreError> {
        let target = self.resolve(dir, None)?;
        if !target.is_dir() {
            return Err(CoreError::InvalidInput(
                "session working directory is not a directory".into(),
            ));
        }
        let inside = run_git_capped(&target, &["rev-parse", "--is-inside-work-tree"], GIT_META_LIMIT).await;
        let is_repo = matches!(&inside, Some(out) if out.success && String::from_utf8_lossy(&out.bytes).trim() == "true");
        if !is_repo {
            return Ok(GitDiffView {
                branch: None,
                status: vec![],
                diff: String::new(),
                truncated: false,
            });
        }

        let branch = run_git_capped(&target, &["rev-parse", "--abbrev-ref", "HEAD"], GIT_META_LIMIT)
            .await
            .filter(|o| o.success)
            .map(|o| String::from_utf8_lossy(&o.bytes).trim().to_string())
            .filter(|s| !s.is_empty());

        let status = match run_git_capped(
            &target,
            &["status", "--porcelain=v1", "-z"],
            GIT_CAPTURE_LIMIT,
        )
        .await
        {
            Some(out) if out.success || out.truncated => {
                // On truncation keep only NUL-terminated records so a partial
                // path is never reported as a real file status.
                let raw = if out.truncated {
                    let end = out
                        .bytes
                        .iter()
                        .rposition(|b| *b == 0)
                        .map(|p| p + 1)
                        .unwrap_or(0);
                    &out.bytes[..end]
                } else {
                    out.bytes.as_slice()
                };
                parse_porcelain_z(raw)
            }
            _ => Vec::new(),
        };

        // Unstaged + staged diff against HEAD when possible, otherwise both diffs separately.
        let has_head = run_git_capped(&target, &["rev-parse", "--verify", "HEAD"], GIT_META_LIMIT)
            .await
            .map(|o| o.success)
            .unwrap_or(false);
        let diff_arg_sets: Vec<Vec<&str>> = if has_head {
            vec![vec![
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--unified=3",
                "HEAD",
            ]]
        } else {
            vec![
                vec![
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--unified=3",
                    "--cached",
                ],
                vec!["diff", "--no-color", "--no-ext-diff", "--unified=3"],
            ]
        };
        let mut diff_bytes: Vec<u8> = Vec::new();
        let mut diff_truncated = false;
        for args in &diff_arg_sets {
            if diff_truncated {
                break;
            }
            let remaining = MAX_DIFF_BYTES.saturating_sub(diff_bytes.len());
            // Read one byte past the remaining budget so exact-fit output is
            // distinguishable from output that was actually cut off.
            let limit = remaining.saturating_add(1);
            if let Some(out) = run_git_capped(&target, args, limit).await {
                if out.bytes.len() > remaining || out.truncated {
                    diff_truncated = true;
                }
                let take = out.bytes.len().min(remaining);
                diff_bytes.extend_from_slice(&out.bytes[..take]);
            }
        }
        let mut truncated = diff_truncated;
        let mut diff = String::from_utf8_lossy(&diff_bytes).into_owned();
        if diff.len() > MAX_DIFF_BYTES {
            truncated = true;
            let mut cut = MAX_DIFF_BYTES;
            while cut > 0 && !diff.is_char_boundary(cut) {
                cut -= 1;
            }
            diff.truncate(cut);
        } else if truncated && diff.ends_with('\u{fffd}') {
            // The byte cap may have split a multi-byte UTF-8 code point.
            diff.pop();
        }
        Ok(GitDiffView {
            branch,
            status,
            diff,
            truncated,
        })
    }
}

async fn run_command_capped(
    program: &str,
    args: &[&str],
    cwd: &Path,
    limit: usize,
) -> Option<CappedOutput> {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let fut = async move {
        let mut child = cmd.spawn().ok()?;
        let mut stdout = child.stdout.take()?;
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut truncated = false;
        loop {
            let n = stdout.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            let remaining = limit.saturating_sub(bytes.len());
            if remaining == 0 {
                truncated = true;
                break;
            }
            if n > remaining {
                bytes.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            bytes.extend_from_slice(&chunk[..n]);
        }
        if truncated {
            let _ = child.kill().await;
        }
        let status = child.wait().await.ok()?;
        Some(CappedOutput {
            success: !truncated && status.success(),
            bytes,
            truncated,
        })
    };
    tokio::time::timeout(GIT_TIMEOUT, fut).await.unwrap_or_default()
}

async fn run_git_capped(cwd: &Path, args: &[&str], limit: usize) -> Option<CappedOutput> {
    run_command_capped("git", args, cwd, limit).await
}

/// Decode a file preview as UTF-8 text. Complete reads must be valid UTF-8;
/// truncated reads may end in the middle of a multi-byte code point, in which
/// case the incomplete tail is dropped. Any NUL byte or invalid sequence before
/// the tail means the file is binary and must not be returned as text.
fn decode_text_prefix(data: Vec<u8>, truncated: bool) -> Option<String> {
    if data.contains(&0) {
        return None;
    }
    if !truncated {
        return String::from_utf8(data).ok();
    }
    match std::str::from_utf8(&data) {
        Ok(s) => Some(s.to_string()),
        Err(err) if err.error_len().is_none() => {
            let valid = &data[..err.valid_up_to()];
            std::str::from_utf8(valid).ok().map(str::to_string)
        }
        Err(_) => None,
    }
}

/// Parse `git status --porcelain=v1 -z`. NUL-terminated fields avoid the
/// C-style quoting (and `old -> new` ambiguity) that affects legacy non-`-z`
/// output for spaces, quotes, arrows and non-ASCII filenames. Rename/copy
/// entries are followed by one extra NUL field holding the source path.
fn parse_porcelain_z(bytes: &[u8]) -> Vec<GitStatusEntry> {
    let mut out = Vec::new();
    let mut fields = bytes.split(|b| *b == 0);
    while let Some(field) = fields.next() {
        if field.len() < 4 || field[2] != b' ' {
            continue;
        }
        let status = String::from_utf8_lossy(&field[..2]).trim().to_string();
        let path = String::from_utf8_lossy(&field[3..]).to_string();
        let is_rename_or_copy = status.contains('R') || status.contains('C');
        out.push(GitStatusEntry { status, path });
        if is_rename_or_copy {
            let _ = fields.next();
        }
    }
    out
}

/// Lexically normalize `.` and `..` without touching the filesystem.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ab-ws-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn rejects_traversal_and_absolute_escape() {
        let root = temp_root("guard");
        let guard = WorkspaceGuard::new(vec![root.clone()]).unwrap();
        assert!(guard.resolve("sub/../file.txt", None).is_ok());
        assert!(guard.resolve("../../etc/passwd", None).is_err());
        assert!(guard.resolve("/etc/passwd", None).is_err());
        assert!(guard.resolve(&root.to_string_lossy(), None).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_escape() {
        let root = temp_root("symlink");
        let outside = temp_root("outside");
        std::fs::write(outside.join("secret.txt"), "top secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("secret-link.txt")).unwrap();
        let guard = WorkspaceGuard::new(vec![root.clone()]).unwrap();
        assert!(guard.resolve("link/secret.txt", None).is_err());
        assert!(guard.resolve("link", None).is_err());
        assert!(guard.resolve("secret-link.txt", None).is_err());
        let listing = guard.list_dir(".", None).await.unwrap();
        assert!(
            !listing.entries.iter().any(|e| e.name == "secret-link.txt"),
            "symlink to an outside file must not be listed: {:?}",
            listing.entries
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn capped_command_kills_runaway_output() {
        let root = temp_root("cap");
        let start = std::time::Instant::now();
        let out = run_command_capped("sh", &["-c", "yes x"], &root, 128)
            .await
            .expect("capped command should return");
        assert!(out.truncated);
        assert!(!out.success);
        assert_eq!(out.bytes.len(), 128);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "runaway output must be killed promptly"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn porcelain_z_preserves_special_paths_and_skips_rename_source() {
        let raw = b" M \"quoted\" name.rs\0R  old -> arrow.txt\0from -> old.txt\0?? unicode-\xe5\x92\x96\xe5\x95\xa1.txt\0";
        let entries = parse_porcelain_z(raw);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].status, "M");
        assert_eq!(entries[0].path, "\"quoted\" name.rs");
        assert_eq!(entries[1].status, "R");
        assert_eq!(entries[1].path, "old -> arrow.txt");
        assert_eq!(entries[2].status, "??");
        assert_eq!(entries[2].path, "unicode-\u{5496}\u{5561}.txt");
    }

    #[tokio::test]
    async fn list_and_read_files() {
        let root = temp_root("io");
        let guard = WorkspaceGuard::new(vec![root.clone()]).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("readme.md"), "hello").unwrap();
        std::fs::write(root.join("bin.dat"), [0u8, 159, 146, 150]).unwrap();

        let listing = guard.list_dir(".", None).await.unwrap();
        assert_eq!(listing.path, ".");
        assert_eq!(listing.entries[0].name, "src");
        assert!(listing.entries[0].is_dir);
        assert!(listing
            .entries
            .iter()
            .any(|e| e.name == "readme.md" && e.size == 5));

        let sub = guard.list_dir("src", None).await.unwrap();
        assert_eq!(sub.entries.len(), 1);
        assert_eq!(sub.entries[0].path, "src/main.rs");

        let file = guard.read_file("src/main.rs", None, 1024).await.unwrap();
        assert_eq!(file.content, "fn main() {}\n");
        assert!(!file.truncated);

        let truncated = guard.read_file("src/main.rs", None, 4).await.unwrap();
        assert!(truncated.truncated);
        assert_eq!(truncated.size, 13);
        assert_eq!(truncated.content, "fn m");

        let empty_prefix = guard.read_file("src/main.rs", None, 0).await.unwrap();
        assert!(empty_prefix.truncated);
        assert!(empty_prefix.content.is_empty());

        assert!(guard.read_file("bin.dat", None, 1024).await.is_err());
        assert!(guard.list_dir("src/main.rs", None).await.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn truncated_preview_rejects_binary_and_cuts_clean_utf8() {
        let root = temp_root("io-trunc");
        let guard = WorkspaceGuard::new(vec![root.clone()]).unwrap();
        let mut big_binary = vec![b'x'; 4];
        big_binary.push(0);
        big_binary.extend_from_slice(&[b'y'; 64]);
        std::fs::write(root.join("big.bin"), big_binary).unwrap();
        std::fs::write(root.join("utf8.txt"), "你好世界").unwrap();

        assert!(guard.read_file("big.bin", None, 8).await.is_err());
        let preview = guard.read_file("utf8.txt", None, 4).await.unwrap();
        assert!(preview.truncated);
        assert_eq!(preview.content, "你");
        assert!(!preview.content.contains('\u{fffd}'));
        let _ = std::fs::remove_dir_all(&root);
    }
}
