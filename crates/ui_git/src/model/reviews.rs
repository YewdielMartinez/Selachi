//! PR review comments of [`GitModel`]: loaded with `gh` only when the PR block is expanded or the
//! user refreshes it (never on a timer), one query in flight and one coalesced. "Mandar al agente"
//! reuses [`GitPanelEvent::AskAgent`] and clicking `file:line` reuses [`GitPanelEvent::OpenFile`],
//! so the host needs no new code.

use std::sync::Arc;

use git_svc::{InlineComment, PrReviews};
use gpui::Context;

use super::{GitModel, GitPanelEvent};
use crate::pr;

/// What the panel knows about the comments of the PR it shows.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ReviewsView {
    /// Not asked yet.
    #[default]
    Idle,
    Loading,
    Ready(Arc<PrReviews>),
    /// Both queries failed (offline, no access).
    Failed,
}

/// The comments and the PR number they belong to.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(super) struct ReviewsState {
    pub pr: u64,
    pub view: ReviewsView,
    pub inflight: bool,
    pub again: bool,
}

impl GitModel {
    /// The comments of PR `number`; `Idle` when they were loaded for another one.
    pub fn reviews_view(&self, number: u64) -> &ReviewsView {
        const IDLE: &ReviewsView = &ReviewsView::Idle;
        if self.reviews.pr == number {
            &self.reviews.view
        } else {
            IDLE
        }
    }

    /// `gh` review queries issued so far (tests: proves there is no polling).
    pub fn reviews_queries(&self) -> u32 {
        self.reviews_queries
    }

    /// The PR block is expanded: loads the comments the first time (a no-op afterwards).
    pub fn ensure_reviews(&mut self, cx: &mut Context<Self>) {
        let Some(number) = self.pr_snapshot().map(|s| s.pr.number) else {
            return;
        };
        if self.reviews_view(number) == &ReviewsView::Idle && !self.reviews.inflight {
            self.load_reviews(number, cx);
        }
    }

    /// Asks `gh` for the comments of PR `number` now (expanding the block or "Actualizar").
    pub(super) fn load_reviews(&mut self, number: u64, cx: &mut Context<Self>) {
        let (Some(client), Some(repo)) = (self.gh.clone(), self.repo.clone()) else {
            return;
        };
        if self.reviews.inflight {
            self.reviews.again = true;
            return;
        }
        if self.reviews.pr != number {
            self.reviews = ReviewsState {
                pr: number,
                ..ReviewsState::default()
            };
        }
        self.reviews.inflight = true;
        self.reviews_queries += 1;
        // A refresh keeps showing the old comments until the new ones arrive.
        if !matches!(self.reviews.view, ReviewsView::Ready(_)) {
            self.reviews.view = ReviewsView::Loading;
        }
        cx.notify();
        let epoch = self.pr_epoch;
        self.reviews_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.review_comments(&repo, number) })
                .await;
            let _ = this.update(cx, |m, cx| m.apply_reviews(epoch, number, result, cx));
        }));
    }

    fn apply_reviews(
        &mut self,
        epoch: u64,
        number: u64,
        result: Option<PrReviews>,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.pr_epoch || self.reviews.pr != number {
            return;
        }
        self.reviews.inflight = false;
        self.reviews.view = match (result, &self.reviews.view) {
            (Some(r), _) => ReviewsView::Ready(Arc::new(r)),
            // A failed refresh keeps what was shown.
            (None, ReviewsView::Ready(_)) => self.reviews.view.clone(),
            (None, _) => ReviewsView::Failed,
        };
        cx.notify();
        if std::mem::take(&mut self.reviews.again) {
            self.load_reviews(number, cx);
        }
    }

    pub(super) fn reset_reviews(&mut self) {
        self.reviews = ReviewsState::default();
        self.reviews_task = None;
    }

    /// "Mandar al agente" on an inline comment (and the replies of its thread): emits
    /// [`GitPanelEvent::AskAgent`] with `file:line`, the text and the instruction to address it.
    pub fn send_inline_comment_to_agent(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(snap) = self.pr_snapshot().cloned() else {
            return;
        };
        let ReviewsView::Ready(reviews) = self.reviews_view(snap.pr.number).clone() else {
            return;
        };
        let Some(root) = reviews.inline.iter().find(|c| c.id == id) else {
            return;
        };
        let mut thread = vec![root];
        thread.extend(
            reviews
                .inline
                .iter()
                .filter(|c| c.id != id && in_thread(&reviews, c, id)),
        );
        cx.emit(GitPanelEvent::AskAgent {
            context_markdown: pr::inline_comment_markdown(&snap.pr, &thread),
        });
    }

    /// "Mandar al agente" on a review summary or a conversation comment (`index` into
    /// [`PrReviews::discussion`]).
    pub fn send_discussion_to_agent(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(snap) = self.pr_snapshot().cloned() else {
            return;
        };
        let ReviewsView::Ready(reviews) = self.reviews_view(snap.pr.number).clone() else {
            return;
        };
        if let Some(item) = reviews.discussion.get(index) {
            cx.emit(GitPanelEvent::AskAgent {
                context_markdown: pr::discussion_markdown(&snap.pr, item),
            });
        }
    }

    /// Click on `path:line` of a comment: the file in the viewer at that line.
    pub fn open_review_location(&mut self, path: &str, line: Option<u32>, cx: &mut Context<Self>) {
        if let Some(root) = self.root() {
            cx.emit(GitPanelEvent::OpenFile {
                path: root.join(path),
                line: line.map(|l| l as usize),
            });
        }
    }
}

/// `c` answers (at any depth) the comment `root`.
fn in_thread(reviews: &PrReviews, c: &InlineComment, root: u64) -> bool {
    let mut parent = c.reply_to;
    // Bounded: a malformed reply loop must not spin.
    for _ in 0..16 {
        match parent {
            Some(p) if p == root => return true,
            Some(p) => {
                parent = reviews
                    .inline
                    .iter()
                    .find(|x| x.id == p)
                    .and_then(|x| x.reply_to);
            }
            None => return false,
        }
    }
    false
}
