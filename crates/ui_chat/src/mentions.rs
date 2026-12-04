//! `@file` mentions: finding the token under the caret, walking a project for candidates and
//! ranking them. Pure (the walk is blocking: run it on the background executor).

use std::ops::Range;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

/// Files listed per project at most.
pub const MAX_FILES: usize = 30_000;
/// Deepest folder level walked.
pub const MAX_DEPTH: usize = 12;

/// The `@relative/path` mention of `path` when it lies inside `root` (compared case-insensitively
/// with `/` and `\` alike, as Windows does). `None` for files elsewhere and for the root itself.
pub fn mention_for(root: &Path, path: &Path) -> Option<String> {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string()
    };
    let (r, f) = (norm(root), norm(path));
    let (rl, fl) = (r.to_lowercase(), f.to_lowercase());
    let rest = fl.strip_prefix(&rl)?.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    // `to_lowercase` can change byte lengths: slice the original by chars instead.
    let skip = r.chars().count() + 1;
    let rel: String = f.chars().skip(skip).collect();
    Some(format_mention(&rel))
}

/// `@rel`, or `@"rel with spaces"` when the path has whitespace (Claude Code reads both forms).
pub fn format_mention(rel: &str) -> String {
    if rel.chars().any(char::is_whitespace) {
        format!("@\"{rel}\"")
    } else {
        format!("@{rel}")
    }
}

/// What dropping `paths` on a chat does: the `@` mentions to type and the paths to attach.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DropPlan {
    /// In drop order, folders end with `/`.
    pub mentions: Vec<String>,
    /// Images (always: the model needs the pixels) and anything outside the project.
    pub attach: Vec<PathBuf>,
}

/// Plans a drop. Inside the project (`root`) files and folders become `@relative/path` mentions,
/// quoted when they contain spaces; images are attached instead (so the agent sees them), and so
/// is everything that lies outside the project. `is_dir` tells folders apart (injected for tests).
pub fn plan_drop(
    root: Option<&Path>,
    paths: &[PathBuf],
    is_dir: impl Fn(&Path) -> bool,
    is_image: impl Fn(&Path) -> bool,
) -> DropPlan {
    let mut plan = DropPlan::default();
    for p in paths {
        let dir = is_dir(p);
        let inside = root
            .filter(|_| !dir || !is_image(p))
            .and_then(|r| mention_for(r, p));
        match inside {
            Some(m) if !is_image(p) => {
                let m = if dir {
                    // `@dir/`: the closing quote of a quoted path goes after the slash.
                    match m.strip_suffix('"') {
                        Some(q) => format!("{q}/\""),
                        None => format!("{m}/"),
                    }
                } else {
                    m
                };
                if !plan.mentions.contains(&m) {
                    plan.mentions.push(m);
                }
            }
            _ => {
                if !plan.attach.contains(p) {
                    plan.attach.push(p.clone());
                }
            }
        }
    }
    plan
}

/// The `@query` token the caret is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionQuery {
    /// Byte range of the whole token, `@` included.
    pub range: Range<usize>,
    pub query: String,
}

/// The mention being typed at `caret`: an `@` that starts a word, followed by non-space text up
/// to the caret.
pub fn mention_at(text: &str, caret: usize) -> Option<MentionQuery> {
    let caret = caret.min(text.len());
    if !text.is_char_boundary(caret) {
        return None;
    }
    let head = &text[..caret];
    // `@"quoted path with spaces` still open at the caret.
    if let Some(i) = head.rfind("@\"") {
        let starts_word = head[..i]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        let rest = &head[i + 2..];
        if starts_word && !rest.contains('"') && !rest.contains('\n') {
            return Some(MentionQuery {
                range: i..caret,
                query: rest.to_string(),
            });
        }
    }
    let start = head.rfind(char::is_whitespace).map_or(0, |i| {
        i + head[i..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &head[start..];
    let query = token.strip_prefix('@')?;
    Some(MentionQuery {
        range: start..caret,
        query: query.to_string(),
    })
}

/// All files under `root` (respecting `.gitignore`, skipping hidden entries), as paths relative to
/// `root` with forward slashes, sorted. Blocking.
pub fn walk_files(root: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let walker = WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .max_depth(Some(MAX_DEPTH))
        .sort_by_file_name(|a, b| a.cmp(b))
        .build();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|n| it.any(|h| h == n))
}

/// Score of `path` for `query` (higher is better), `None` when it does not match.
pub fn score(path: &str, query: &str) -> Option<i32> {
    let p = path.to_lowercase();
    let q = query.to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let base = p.rsplit('/').next().unwrap_or(&p);
    let s = if base == q {
        1000
    } else if base.starts_with(&q) {
        800 - (base.len() - q.len()).min(100) as i32
    } else if base.contains(&q) {
        600
    } else if p.contains(&q) {
        400
    } else if is_subsequence(&q, &p) {
        200
    } else {
        return None;
    };
    Some(s)
}

/// The best `limit` files for `query`. An empty query lists the shallowest files first.
pub fn filter_files(files: &[String], query: &str, limit: usize) -> Vec<String> {
    let mut scored: Vec<(i32, usize, &String)> = files
        .iter()
        .filter_map(|f| {
            let depth = f.matches('/').count();
            score(f, query).map(|s| {
                (
                    s,
                    if query.is_empty() {
                        depth * 1000 + f.len()
                    } else {
                        f.len()
                    },
                    f,
                )
            })
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, f)| f.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_mention_under_the_caret() {
        assert_eq!(
            mention_at("@", 1),
            Some(MentionQuery {
                range: 0..1,
                query: String::new()
            })
        );
        let t = "mira @src/ma";
        assert_eq!(
            mention_at(t, t.len()),
            Some(MentionQuery {
                range: 5..12,
                query: "src/ma".into()
            })
        );
        // not a word start
        assert_eq!(mention_at("a@b", 3), None);
        // a space ended the token
        assert_eq!(mention_at("@a b", 4), None);
        // caret in the middle of the token: the query stops at the caret
        assert_eq!(
            mention_at("@abcdef", 3),
            Some(MentionQuery {
                range: 0..3,
                query: "ab".into()
            })
        );
        // newlines also start a word
        assert_eq!(
            mention_at("hola\n@x", 7),
            Some(MentionQuery {
                range: 5..7,
                query: "x".into()
            })
        );
        assert_eq!(mention_at("sin arroba", 4), None);
        // multi-byte neighbours do not panic
        assert_eq!(
            mention_at("ñ @é", 6),
            Some(MentionQuery {
                range: 3..6,
                query: "é".into()
            })
        );
    }

    #[test]
    fn ranks_names_before_paths() {
        let files: Vec<String> = [
            "src/lib.rs",
            "src/main.rs",
            "docs/main-notes.md",
            "README.md",
            "crates/app/src/main.rs",
        ]
        .map(String::from)
        .to_vec();
        let top = filter_files(&files, "main", 10);
        assert_eq!(top[0], "src/main.rs");
        assert!(top.contains(&"docs/main-notes.md".to_string()));
        assert!(!top.contains(&"README.md".to_string()));
        assert_eq!(
            filter_files(&files, "readme", 3),
            vec!["README.md".to_string()]
        );
        // subsequence fallback
        assert_eq!(
            filter_files(&files, "cap", 3),
            vec!["crates/app/src/main.rs".to_string()]
        );
        // empty query: shallow first
        assert_eq!(
            filter_files(&files, "", 2),
            vec!["README.md".to_string(), "src/lib.rs".to_string()]
        );
        assert!(filter_files(&files, "zzz", 5).is_empty());
    }

    #[test]
    fn walk_respects_gitignore_and_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        std::fs::create_dir_all(r.join("src")).unwrap();
        std::fs::create_dir_all(r.join("target")).unwrap();
        std::fs::create_dir_all(r.join(".git")).unwrap();
        std::fs::write(r.join("src/a.rs"), "x").unwrap();
        std::fs::write(r.join("b.md"), "x").unwrap();
        std::fs::write(r.join("target/junk.o"), "x").unwrap();
        std::fs::write(r.join(".git/HEAD"), "x").unwrap();
        std::fs::write(r.join(".gitignore"), "target/\n").unwrap();
        let files = walk_files(r, 100);
        assert_eq!(files, vec!["b.md".to_string(), "src/a.rs".to_string()]);
        assert_eq!(walk_files(r, 1).len(), 1);
    }

    #[test]
    fn dropped_files_inside_the_project_become_mentions() {
        let root = Path::new(r"C:\dev\Selachi");
        assert_eq!(
            mention_for(root, Path::new(r"C:\dev\Selachi\crates\app\main.rs")).as_deref(),
            Some("@crates/app/main.rs")
        );
        assert_eq!(
            mention_for(root, Path::new(r"c:\DEV\selachi\README.md")).as_deref(),
            Some("@README.md")
        );
        assert_eq!(
            mention_for(root, Path::new(r"C:\dev\Selachi-other\x.rs")),
            None,
            "a sibling with the same prefix is outside"
        );
        assert_eq!(mention_for(root, Path::new(r"D:\elsewhere\x.rs")), None);
        assert_eq!(mention_for(root, root), None);
        assert_eq!(
            mention_for(Path::new("/home/u/p"), Path::new("/home/u/p/src/a b.rs")).as_deref(),
            Some("@\"src/a b.rs\"")
        );
    }

    fn img(p: &Path) -> bool {
        p.extension().is_some_and(|e| e == "png")
    }

    #[test]
    fn drop_plan_mentions_inside_attaches_images_and_outsiders() {
        let root = Path::new("/p");
        let paths: Vec<PathBuf> = [
            "/p/src/a.rs",
            "/p/my docs/x y.md",
            "/p/src",
            "/p/my docs",
            "/p/shot.png",
            "/other/z.txt",
            "/p/src/a.rs",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let dirs = |p: &Path| matches!(p.to_str(), Some("/p/src" | "/p/my docs"));
        let plan = plan_drop(Some(root), &paths, dirs, img);
        assert_eq!(
            plan.mentions,
            vec![
                "@src/a.rs".to_string(),
                "@\"my docs/x y.md\"".into(),
                "@src/".into(),
                "@\"my docs/\"".into(),
            ]
        );
        assert_eq!(
            plan.attach,
            vec![PathBuf::from("/p/shot.png"), PathBuf::from("/other/z.txt")]
        );
        // no project: everything is attached
        let plan = plan_drop(None, &paths[..2], dirs, img);
        assert!(plan.mentions.is_empty());
        assert_eq!(plan.attach.len(), 2);
    }

    #[test]
    fn quoted_mentions_are_parsed_while_open() {
        let q = mention_at("mira @\"my docs/x", 16).unwrap();
        assert_eq!((q.range, q.query.as_str()), (5..16, "my docs/x"));
        assert!(mention_at("mira @\"a b\" y", 14).is_none(), "closed quote");
        assert_eq!(mention_at("a@\"x", 4), None, "not at the start of a word");
    }
}
