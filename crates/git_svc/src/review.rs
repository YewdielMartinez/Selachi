//! Review comments of a pull request: the inline ones (a file and a line) and the top-level
//! reviews / comments. Pure parsing of what `gh` prints; the queries live in
//! [`crate::GhClient::review_comments`].
//!
//! * `gh pr view <n> --json reviews,comments`: `{"reviews": [...], "comments": [...]}`.
//! * `gh api --paginate repos/{owner}/{repo}/pulls/<n>/comments`: the REST list of inline review
//!   comments. `--paginate` prints one JSON array per page back to back, so the parser accepts a
//!   stream of arrays.

use serde_json::Value;

use crate::gh::parse_time;

/// What a top-level item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewKind {
    Approved,
    ChangesRequested,
    /// A review that only comments.
    Commented,
    Dismissed,
    /// A plain comment of the conversation tab.
    Comment,
}

/// A review (with its summary text) or a conversation comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrDiscussionItem {
    pub author: String,
    pub body: String,
    pub kind: ReviewKind,
    /// Link to the item on GitHub (empty when `gh` did not give one).
    pub url: String,
    /// Unix seconds.
    pub time: Option<i64>,
}

/// A comment on a line of the diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineComment {
    pub id: u64,
    pub author: String,
    pub body: String,
    /// Path relative to the repository, forward slashes.
    pub path: String,
    /// The line it points at (the current one, else the one it was made on).
    pub line: Option<u32>,
    /// First line of a multi-line comment.
    pub start_line: Option<u32>,
    /// The diff it was made on no longer exists (the line moved or was removed).
    pub outdated: bool,
    /// The comment it answers.
    pub reply_to: Option<u64>,
    pub url: String,
    /// Unix seconds.
    pub time: Option<i64>,
}

impl InlineComment {
    /// `src/lib.rs:42` (`src/lib.rs` when the line is unknown).
    pub fn location(&self) -> String {
        match self.line {
            Some(l) => format!("{}:{l}", self.path),
            None => self.path.clone(),
        }
    }
}

/// Everything asked about one PR.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PrReviews {
    /// Oldest first.
    pub discussion: Vec<PrDiscussionItem>,
    /// Grouped by file, threads together (a reply right after the comment it answers).
    pub inline: Vec<InlineComment>,
    /// The query worked (an empty list with `false` means "unknown", not "no comments").
    pub discussion_known: bool,
    pub inline_known: bool,
}

impl PrReviews {
    pub fn is_empty(&self) -> bool {
        self.discussion.is_empty() && self.inline.is_empty()
    }
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn login(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .unwrap_or("alguien")
        .to_owned()
}

/// Parses `gh pr view --json reviews,comments`. `None` when the text is not a JSON object.
/// Reviews without text are dropped unless they approve or request changes; pending (draft)
/// reviews and minimized comments are dropped.
pub fn parse_pr_discussion(json: &str) -> Option<Vec<PrDiscussionItem>> {
    let v: Value = serde_json::from_str(json).ok()?;
    let obj = v.as_object()?;
    let mut out: Vec<PrDiscussionItem> = Vec::new();
    for r in obj
        .get("reviews")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = match s(r, "state").to_ascii_uppercase().as_str() {
            "APPROVED" => ReviewKind::Approved,
            "CHANGES_REQUESTED" => ReviewKind::ChangesRequested,
            "COMMENTED" => ReviewKind::Commented,
            "DISMISSED" => ReviewKind::Dismissed,
            _ => continue,
        };
        let body = s(r, "body").trim().to_owned();
        if body.is_empty() && matches!(kind, ReviewKind::Commented | ReviewKind::Dismissed) {
            continue;
        }
        out.push(PrDiscussionItem {
            author: login(r, "author"),
            body,
            kind,
            url: s(r, "url"),
            time: parse_time(&s(r, "submittedAt")),
        });
    }
    for c in obj
        .get("comments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let body = s(c, "body").trim().to_owned();
        if body.is_empty() || c.get("isMinimized").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        out.push(PrDiscussionItem {
            author: login(c, "author"),
            body,
            kind: ReviewKind::Comment,
            url: s(c, "url"),
            time: parse_time(&s(c, "createdAt")),
        });
    }
    // Stable: items without a date keep their order after the dated ones.
    out.sort_by_key(|i| i.time.unwrap_or(i64::MAX));
    Some(out)
}

/// Parses the REST list of inline review comments (one array, or several back to back as
/// `gh api --paginate` prints them). `None` when nothing in the text is a JSON array.
pub fn parse_inline_comments(json: &str) -> Option<Vec<InlineComment>> {
    let mut any = false;
    let mut all: Vec<InlineComment> = Vec::new();
    for page in serde_json::Deserializer::from_str(json).into_iter::<Value>() {
        let Ok(Value::Array(items)) = page else {
            break;
        };
        any = true;
        all.extend(items.iter().filter_map(parse_inline));
    }
    any.then(|| order_threads(all))
}

fn parse_inline(v: &Value) -> Option<InlineComment> {
    let id = v.get("id")?.as_u64()?;
    let path = s(v, "path");
    if path.is_empty() {
        return None;
    }
    let num = |k: &str| {
        v.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let current = num("line");
    Some(InlineComment {
        id,
        author: v
            .get("user")
            .and_then(|u| u.get("login"))
            .and_then(Value::as_str)
            .unwrap_or("alguien")
            .to_owned(),
        body: s(v, "body").trim().to_owned(),
        path,
        line: current.or_else(|| num("original_line")),
        start_line: num("start_line").or_else(|| num("original_start_line")),
        outdated: current.is_none(),
        reply_to: v.get("in_reply_to_id").and_then(Value::as_u64),
        url: s(v, "html_url"),
        time: parse_time(&s(v, "created_at")),
    })
}

/// Roots ordered by file, line and date; each followed by its replies, oldest first. A reply
/// whose parent is missing (deleted, or past the page limit) stands as a root.
fn order_threads(all: Vec<InlineComment>) -> Vec<InlineComment> {
    let ids: std::collections::HashSet<u64> = all.iter().map(|c| c.id).collect();
    let (mut replies, mut roots): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|c| c.reply_to.is_some_and(|p| ids.contains(&p)));
    roots.sort_by(|a, b| (&a.path, a.line, a.time, a.id).cmp(&(&b.path, b.line, b.time, b.id)));
    replies.sort_by_key(|c| (c.time, c.id));
    let mut out = Vec::with_capacity(roots.len() + replies.len());
    for root in roots {
        let id = root.id;
        out.push(root);
        // A reply to a reply (rare) is listed under the thread's root all the same.
        let mut queue = vec![id];
        while let Some(parent) = queue.pop() {
            for r in replies.iter().filter(|r| r.reply_to == Some(parent)) {
                queue.push(r.id);
                out.push(r.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: &str = include_str!("../tests/fixtures/pr_view_reviews.json");

    #[test]
    fn discussion_filters_and_orders() {
        let d = parse_pr_discussion(VIEW).unwrap();
        let who: Vec<_> = d.iter().map(|i| (i.author.as_str(), i.kind)).collect();
        assert_eq!(
            who,
            [
                ("alguien", ReviewKind::Dismissed),
                ("bob", ReviewKind::ChangesRequested),
                ("carol", ReviewKind::Comment),
                ("frank", ReviewKind::Approved),
            ]
        );
        assert_eq!(d[1].body, "Falta manejar el error.");
        assert_eq!(d[2].url, "https://github.com/o/r/pull/7#issuecomment-1");
        assert!(d[3].body.is_empty());
        assert!(d[1].time.is_some());
    }

    #[test]
    fn discussion_garbage() {
        assert!(parse_pr_discussion("not json").is_none());
        assert!(parse_pr_discussion("[]").is_none());
        assert_eq!(parse_pr_discussion("{}").unwrap(), []);
    }

    const PAGES: &str = include_str!("../tests/fixtures/pr_inline_comments.json");

    #[test]
    fn inline_comments_group_into_threads() {
        let all = parse_inline_comments(PAGES).unwrap();
        let ids: Vec<u64> = all.iter().map(|c| c.id).collect();
        // Files in order, the reply right after its comment, the orphan as a root.
        assert_eq!(ids, [10, 12, 13, 20, 21]);
        let first = &all[0];
        assert_eq!(first.path, "a.rs");
        assert_eq!(first.line, Some(3));
        assert_eq!(first.start_line, Some(1));
        assert_eq!(first.location(), "a.rs:3");
        assert!(!first.outdated);
        let c12 = all.iter().find(|c| c.id == 12).unwrap();
        assert_eq!(c12.body, "Esto puede ser None.");
        assert_eq!(c12.location(), "src/lib.rs:42");
        assert_eq!(c12.url, "https://github.com/o/r/pull/7#discussion_r12");
        let c20 = all.iter().find(|c| c.id == 20).unwrap();
        assert!(c20.outdated);
        assert_eq!(c20.line, Some(7));
        assert_eq!(all.iter().find(|c| c.id == 13).unwrap().reply_to, Some(12));
    }

    #[test]
    fn inline_garbage_and_empty() {
        assert!(parse_inline_comments("").is_none());
        assert!(parse_inline_comments("{\"message\":\"Not Found\"}").is_none());
        assert_eq!(parse_inline_comments("[]").unwrap(), []);
    }

    #[test]
    fn location_without_a_line() {
        let c = InlineComment {
            id: 1,
            author: "a".into(),
            body: "b".into(),
            path: "x.rs".into(),
            line: None,
            start_line: None,
            outdated: true,
            reply_to: None,
            url: String::new(),
            time: None,
        };
        assert_eq!(c.location(), "x.rs");
    }
}
