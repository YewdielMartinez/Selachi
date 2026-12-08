use chat_core::ThreadId;

use crate::policy::{Caller, Permission, Refusal, RefusalCode, ENV_PARENT_THREAD};

use super::local_day_start_ms;

use super::Harness;

impl Harness {
    pub(super) fn check_budgets(&self, agent: &str, now: i64) -> Result<(), Refusal> {
        if self.cfg.daily_token_budget > 0 {
            let used = self
                .registry
                .billable_tokens_between(local_day_start_ms(now), i64::MAX);
            if used >= self.cfg.daily_token_budget {
                return Err(Refusal::new(
                    RefusalCode::DailyBudget,
                    format!(
                        "the daily delegation budget is spent ({used} of {} billable tokens today); it resets at local midnight \
                         ([delegation] daily_token_budget)",
                        self.cfg.daily_token_budget
                    ),
                ));
            }
        }
        let threshold = self.cfg.weekly_usage_threshold_percent;
        if threshold > 0.0 {
            if let Some(l) = self.usage.weekly_used_percent(agent, now) {
                if l.used_percent > threshold {
                    return Err(Refusal::new(
                        RefusalCode::WeeklyUsage,
                        format!(
                            "{agent} has used {:.0} % of its weekly limit ({}), above the {threshold:.0} % threshold \
                             ([delegation] weekly_usage_threshold_percent); pick another agent or wait for the reset",
                            l.used_percent, l.source
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// The calling session as it is **now**. The environment of a chat thread's agent is fixed when
    /// the process starts, so a permission lowered afterwards (the pill) is read from `chat.db`: the
    /// caller gets the minimum of both, and a parent thread that cannot be found fails closed to
    /// read-only. A caller without a parent thread (a terminal, a script) is what the environment
    /// says. The strings are notes for the result.
    pub(super) fn caller_now(&self) -> (Caller, Vec<String>, Option<String>) {
        let mut c = self.caller.clone();
        let mut notes = Vec::new();
        let Some(p) = c.parent_thread else {
            return (c, notes, None);
        };
        let parent = self
            .store()
            .ok()
            .and_then(|s| s.get_thread(ThreadId(p)).ok().flatten());
        let mut lowered = None;
        match parent {
            Some(rec) => {
                let now = Permission::from_driver(rec.permission).min(Permission::AcceptEdits);
                if now < c.permission {
                    let why = format!(
                        "el hilo padre {p} tiene ahora el permiso {now} (la sesión empezó con {}); la delegación queda limitada a {now}",
                        c.permission
                    );
                    notes.push(why.clone());
                    lowered = Some(why);
                    c.permission = now;
                }
            }
            None => {
                notes.push(format!("{ENV_PARENT_THREAD}={p} is not a thread of this chat database; the run was not linked to a parent; its permission is limited to read-only (unknown parent)"));
                c.parent_thread = None;
                c.permission = Permission::ReadOnly;
            }
        }
        (c, notes, lowered)
    }
}
