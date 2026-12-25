//! Dronte pieces of the composer (M3): debounced `@` autocomplete (`mention_complete`), fichas in
//! the text, hover card (`mention_query`), and the send pipeline (structure expanded; rows only
//! after the user answers «Incluir» in the mk_ui dialog). All requests run on the background
//! executor; nothing polls or keeps a timer alive at rest.

use std::time::Duration;

use super::*;
use crate::dronte::{Mention, MentionCard};
use crate::dronte_mentions::{
    INLINE_MAX_LINES, MentionHit, find_mentions, rows_question, split_mentions,
    structure_markdown,
};

mod card;
pub(crate) use card::DronteCardState;
#[cfg(test)]
use card::dronte_chip_selector;

/// Debounce of the Dronte `@` autocomplete.
pub(crate) const DRONTE_COMPLETE_DEBOUNCE: Duration = Duration::from_millis(120);
/// Most rows asked to Dronte after the user allows it.
const MENTION_ROWS: u32 = 50;

/// A message waiting for the Dronte cards and/or the user's answer about rows.
pub(super) struct PendingDronteSend {
    pub text: String,
    pub hits: Vec<MentionHit>,
    pub cards: Vec<Option<MentionCard>>,
    pub rows: Vec<Option<Vec<Vec<Option<String>>>>>,
    /// `Some(true)` Incluir, `Some(false)` Solo estructura; `None` not answered yet.
    pub decisions: Vec<Option<bool>>,
    pub emit: Emit,
}

/// The mk_ui dialog asking whether to include rows of `index`.
#[derive(Clone, Debug)]
pub(super) struct DronteRowsPrompt {
    pub index: usize,
    pub question: String,
}

fn needs_rows_permission(card: &MentionCard) -> bool {
    card.status.as_deref() == Some(dronte_link::mention_status::ROWS_REQUIRE_PERMISSION)
}

impl Composer {
    /// Starts (or cancels and restarts) the one-shot debounce for Dronte autocomplete. Returns
    /// whether a request was scheduled (false without a Dronte client).
    pub(super) fn spawn_dronte_complete(&mut self, prefix: String, cx: &mut Context<Self>) -> bool {
        self.dronte_complete_task = None;
        let Some(client) = crate::dronte::client(cx) else {
            return false;
        };
        self.dronte_seq = self.dronte_seq.wrapping_add(1);
        let seq = self.dronte_seq;
        self.dronte_complete_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(DRONTE_COMPLETE_DEBOUNCE)
                .await;
            let asked = prefix.clone();
            let result = cx
                .background_executor()
                .spawn(async move { client.mention_complete(&asked) })
                .await;
            let _ = this.update(cx, |c, cx| {
                c.finish_dronte_complete(seq, &prefix, result, cx)
            });
        }));
        true
    }

    fn finish_dronte_complete(
        &mut self,
        seq: u64,
        prefix: &str,
        result: Result<Vec<crate::dronte::MentionCandidate>, String>,
        cx: &mut Context<Self>,
    ) {
        if seq != self.dronte_seq {
            return;
        }
        let Some(mention) = self.mention.as_mut() else {
            return;
        };
        if mention.query.query != prefix {
            return;
        }
        mention.loading_dronte = false;
        // Without Dronte the section simply does not appear (no error).
        if let Ok(candidates) = result {
            if let Some(start) = mention.dronte_start.take() {
                mention.items.truncate(start);
                mention.dronte.clear();
            }
            let start = mention.items.len();
            for candidate in candidates.into_iter().take(50) {
                mention.items.push(candidate.label.clone());
                mention.dronte.push(candidate);
            }
            if !mention.dronte.is_empty() {
                mention.dronte_start = Some(start);
            }
            mention.selected = mention.selected.min(mention.items.len().saturating_sub(1));
            let capture = !mention.items.is_empty();
            self.field.update(cx, |f, _| f.set_capture_nav(capture));
        }
        cx.notify();
    }

    // ----- send pipeline ------------------------------------------------------------------

    /// Entry of Send / SendNow / Schedule: expands Dronte mentions before the ambient pipeline.
    pub(super) fn dispatch_dronte(
        &mut self,
        text: String,
        emit: Emit,
        fichas: HashMap<String, Mention>,
        cx: &mut Context<Self>,
    ) {
        let pairs: Vec<(String, Mention)> = fichas.into_iter().collect();
        let hits = find_mentions(&text, &pairs);
        if hits.is_empty() {
            self.dispatch(text, emit, cx);
            return;
        }
        let Some(client) = crate::dronte::client(cx) else {
            self.dispatch(text, emit, cx);
            return;
        };
        let asked = hits.clone();
        cx.spawn(async move |this, cx| {
            let cards = cx
                .background_executor()
                .spawn(async move {
                    asked
                        .iter()
                        .map(|hit| client.mention_query(&hit.mention).ok())
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |c, cx| c.on_dronte_cards(text, hits, cards, emit, cx));
        })
        .detach();
        cx.notify();
    }

    fn on_dronte_cards(
        &mut self,
        text: String,
        hits: Vec<MentionHit>,
        cards: Vec<Option<MentionCard>>,
        emit: Emit,
        cx: &mut Context<Self>,
    ) {
        let n = hits.len();
        self.pending_dronte = Some(PendingDronteSend {
            text,
            hits,
            cards,
            rows: vec![None; n],
            decisions: vec![None; n],
            emit,
        });
        self.advance_dronte(cx);
    }

    /// Shows the next rows dialog, or finishes the send when every card is resolved.
    fn advance_dronte(&mut self, cx: &mut Context<Self>) {
        let next = self.pending_dronte.as_ref().and_then(|pending| {
            pending.cards.iter().enumerate().find_map(|(i, card)| {
                let unanswered = pending.decisions.get(i).copied().flatten().is_none();
                let card = card.as_ref()?;
                (unanswered && needs_rows_permission(card)).then(|| (i, rows_question(card)))
            })
        });
        if let Some((index, question)) = next {
            self.dronte_prompt = Some(DronteRowsPrompt { index, question });
            cx.notify();
            return;
        }
        self.dronte_prompt = None;
        let Some(pending) = self.pending_dronte.take() else {
            return;
        };
        let mut emit = pending.emit;
        let (expanded, hints) = match &mut emit {
            // Long structures (a table with many columns) travel as attachments: the message keeps
            // the user's words and the chat shows a chip instead of the whole schema.
            Emit::Send { attachments }
            | Emit::SendNow { attachments }
            | Emit::Schedule { attachments, .. } => {
                let (text, blocks, hints) = split_mentions(
                    &pending.text,
                    &pending.hits,
                    &pending.cards,
                    &pending.rows,
                    INLINE_MAX_LINES,
                );
                let mut text = text;
                for block in blocks {
                    match save_dronte_text(&block.token, &block.markdown) {
                        Ok(path) => attachments.push(path),
                        Err(e) => {
                            log::warn!("composer: failed to save a Dronte mention: {e}");
                            // Without the file the structure still reaches the agent.
                            text.push_str("\n\n");
                            text.push_str(&block.markdown);
                        }
                    }
                }
                (text, hints)
            }
        };
        if let Some(hint) = hints.into_iter().next() {
            self.notice = Some(SharedString::from(hint));
        }
        self.dispatch(expanded, emit, cx);
        cx.notify();
    }

    /// Answer of the mk_ui dialog. `false` = Solo estructura (never asks `mention_rows`).
    pub(super) fn answer_dronte_rows(&mut self, include: bool, cx: &mut Context<Self>) {
        let Some(prompt) = self.dronte_prompt.take() else {
            return;
        };
        let index = prompt.index;
        let Some(pending) = self.pending_dronte.as_mut() else {
            return;
        };
        if index >= pending.decisions.len() {
            return;
        }
        pending.decisions[index] = Some(include);
        if !include {
            self.advance_dronte(cx);
            return;
        }
        let mention = pending.hits.get(index).map(|hit| hit.mention.clone());
        let Some(mention) = mention else {
            self.advance_dronte(cx);
            return;
        };
        let Some(client) = crate::dronte::client(cx) else {
            self.advance_dronte(cx);
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.mention_rows(&mention, MENTION_ROWS) })
                .await;
            let _ = this.update(cx, |c, cx| {
                let rows = result
                    .ok()
                    .and_then(|cards| cards.into_iter().find(|card| !card.rows.is_empty()));
                if let Some(pending) = c.pending_dronte.as_mut()
                    && let Some(rows) = rows
                    && let Some(slot) = pending.rows.get_mut(index)
                {
                    *slot = Some(rows.rows);
                }
                c.advance_dronte(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// The mk_ui dialog «¿Incluir N filas de <resultado> en el mensaje?».
    pub(super) fn dronte_rows_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prompt = self.dronte_prompt.as_ref()?;
        let t = self.theme;
        let question = prompt.question.clone();
        let dismiss = cx.entity();
        let footer = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                div()
                    .debug_selector(|| "dronte-rows-structure".to_string())
                    .child(
                        GhostButton::new("dronte-rows-structure-btn", &t, "Solo estructura")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.answer_dronte_rows(false, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "dronte-rows-include".to_string())
                    .child(
                        Button::primary("dronte-rows-include-btn", &t, "Incluir").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.answer_dronte_rows(true, cx)
                            }),
                        ),
                    ),
            );
        Some(
            Dialog::new("dronte-rows-dialog", &t)
                .open(true)
                .width(460.0)
                .title(question)
                .description("Las filas solo se añaden al mensaje si lo confirmas.")
                .on_close(move |_window, cx| {
                    dismiss.update(cx, |c, cx| {
                        if c.dronte_prompt.is_some() {
                            c.answer_dronte_rows(false, cx);
                        }
                    });
                })
                .child(
                    div()
                        .text_size(px(t.typography.ui_size_sm))
                        .text_color(t.colors.muted)
                        .child("Dronte no envía las filas hasta que pulses «Incluir»."),
                )
                .footer(footer)
                .into_any_element(),
        )
    }
}

/// Saves the structure of a long Dronte mention as a pasted text named after its token
/// (`pasted-text-dronte-clientes-<ts>-<seq>.txt`): the runtime inlines it into the prompt and the
/// message shows it as a «@clientes» chip.
fn save_dronte_text(token: &str, markdown: &str) -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(chat_core::pasted::PASTE_DIR);
    std::fs::create_dir_all(&dir)?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let seq = super::PASTE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!(
        "{}{}{}-{ts}-{seq}.txt",
        chat_core::pasted::PASTED_TEXT_PREFIX,
        chat_core::pasted::DRONTE_MARK,
        chat_core::pasted::dronte_slug(token)
    );
    let path = dir.join(name);
    std::fs::write(&path, markdown)?;
    Ok(path)
}

/// Text sent for a single card (used by tests).
#[allow(dead_code)]
pub(crate) fn expanded_structure(token: &str, card: &MentionCard) -> String {
    structure_markdown(token, card)
}

#[cfg(test)]
impl Composer {
    /// Last `mention_query` answer for `token` (hover-card assertions).
    pub(crate) fn test_dronte_card(&self, token: &str) -> Option<Result<MentionCard, String>> {
        match self.dronte_cards.get(token)? {
            DronteCardState::Ready(result) => Some(result.clone().map(|card| *card)),
            DronteCardState::Loading => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chip_selectors_are_plain_ids() {
        assert_eq!(dronte_chip_selector("@clientes"), "clientes");
        assert_eq!(
            dronte_chip_selector("@query:clientes activos"),
            "query-clientes-activos"
        );
    }
}
