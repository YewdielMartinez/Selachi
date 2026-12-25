//! Scheduled messages (backlog): "deja esto para que se envíe a las 14:30".
//!
//! * **Model**: [`Schedule`], [`Destination`] (a chat thread or a terminal tab) and
//!   [`ScheduleState`] (pending / sent / expired / orphan).
//! * **Persistence**: a plain JSON file, `<data dir>/scheduled.json`. It is machine-managed
//!   (never hand-edited), so JSON is enough; writes are atomic.
//! * **Pure logic** with an injectable clock (`now` is unix milliseconds in every function):
//!   the next deadline, which schedules are due, and the parsing of human expressions
//!   (`"en 30 min"`, `"en 1 h"`, `"mañana 9:00"`, `"14:30"`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::error::{Result, StoreError};
use crate::paths;

use chrono::TimeZone;

/// Where a scheduled message goes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Destination {
    /// A chat thread (its `chat_core::ThreadId`).
    Chat { thread_id: i64 },
    /// A terminal tab (the gpui entity id of the `TerminalTab`).
    Terminal { tab_id: u64 },
}

impl Destination {
    /// The chat thread id, if this targets a chat thread.
    pub fn thread_id(&self) -> Option<i64> {
        match self {
            Destination::Chat { thread_id } => Some(*thread_id),
            Destination::Terminal { .. } => None,
        }
    }

    /// The terminal tab id, if this targets a terminal tab.
    pub fn tab_id(&self) -> Option<u64> {
        match self {
            Destination::Terminal { tab_id } => Some(*tab_id),
            Destination::Chat { .. } => None,
        }
    }
}

/// Lifecycle of a scheduled message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleState {
    /// Waiting for its time.
    Pending,
    /// Delivered (kept for the list until dismissed).
    Sent,
    /// The app was closed when it was due: the user decides ("Enviar ahora" / "Descartar").
    Expired,
    /// The destination no longer exists (thread/tab closed); never delivered automatically.
    Orphan,
}

/// One scheduled message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub id: u64,
    pub destination: Destination,
    pub text: String,
    /// Files that go with the message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PathBuf>,
    /// Unix milliseconds when it should be delivered.
    pub at_ms: i64,
    pub state: ScheduleState,
    /// Unix milliseconds when it was scheduled.
    pub created_ms: i64,
}

impl Schedule {
    pub fn new(
        id: u64,
        destination: Destination,
        text: impl Into<String>,
        at_ms: i64,
        created_ms: i64,
    ) -> Self {
        Self {
            id,
            destination,
            text: text.into(),
            attachments: Vec::new(),
            at_ms,
            state: ScheduleState::Pending,
            created_ms,
        }
    }

    pub fn with_attachments(mut self, attachments: Vec<PathBuf>) -> Self {
        self.attachments = attachments;
        self
    }

    /// The attached files that are no longer on disk.
    pub fn missing_attachments(&self) -> Vec<&Path> {
        self.attachments
            .iter()
            .map(PathBuf::as_path)
            .filter(|p| !p.exists())
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Pure logic (injectable clock)
// ---------------------------------------------------------------------------------------------

/// The earliest `at_ms` of a pending schedule, if any. The single timer waits until this
/// instant (`None` = nothing pending, no timer). A deadline already in the past is returned as is:
/// the caller computes `max(0, at - now)` and wakes immediately.
pub fn next_deadline(schedules: &[Schedule]) -> Option<i64> {
    schedules
        .iter()
        .filter(|s| s.state == ScheduleState::Pending)
        .map(|s| s.at_ms)
        .min()
}

/// What to do with the saved list when the app starts. Nothing is delivered here (a delivery
/// spends tokens; the user decides):
///
/// * entries already delivered ([`ScheduleState::Sent`]) are dropped;
/// * a pending schedule whose time already passed becomes [`ScheduleState::Expired`];
/// * a pending or expired schedule aimed at a terminal becomes [`ScheduleState::Orphan`]: shells do
///   not survive a restart and a tab id is only meaningful within one run.
///
/// Returns `(expired, orphaned)`: how many entries changed to each state.
pub fn reconcile_on_start(schedules: &mut Vec<Schedule>, now: i64) -> (usize, usize) {
    schedules.retain(|s| s.state != ScheduleState::Sent);
    let (mut expired, mut orphaned) = (0, 0);
    for s in schedules.iter_mut() {
        if s.state == ScheduleState::Orphan {
            continue;
        }
        if matches!(s.destination, Destination::Terminal { .. }) {
            s.state = ScheduleState::Orphan;
            orphaned += 1;
        } else if s.state == ScheduleState::Pending && s.at_ms <= now {
            s.state = ScheduleState::Expired;
            expired += 1;
        }
    }
    (expired, orphaned)
}

/// Indexes of the pending schedules that are due at `now` (`at_ms <= now`).
pub fn due_indexes(schedules: &[Schedule], now: i64) -> Vec<usize> {
    schedules
        .iter()
        .enumerate()
        .filter(|(_, s)| s.state == ScheduleState::Pending && s.at_ms <= now)
        .map(|(i, _)| i)
        .collect()
}

/// Parses a scheduling expression into an absolute unix millisecond timestamp.
///
/// | form | meaning |
/// |---|---|
/// | `en 30 min`, `en 5 m`, `en 1 minuto(s)` | now + N minutes |
/// | `en 1 h`, `en 2 horas`, `en 1 hora` | now + N hours |
/// | `mañana 9:00` / `mañana 09:00` | tomorrow at HH:MM, local time |
/// | `14:30` | today at HH:MM, or tomorrow when already past |
/// | `hoy 18:00` | today at HH:MM (`None` when already past) |
/// | `lunes 9:00`, `el lunes a las 9:00` | the next Monday at HH:MM |
/// | `24/12 18:00` | that day at HH:MM, this year or the next one |
///
/// Returns `None` when the input is not understood.
pub fn parse_when(input: &str, now: i64) -> Option<i64> {
    let input = input.trim();
    let lower = input.to_lowercase();
    let lower = lower.trim();

    if let Some(rest) = lower
        .strip_prefix("mañana")
        .or_else(|| lower.strip_prefix("manana"))
    {
        return parse_hhmm(rest.trim()).and_then(|(h, m)| tomorrow_at(h, m, now));
    }
    if let Some(rest) = lower.strip_prefix("en ") {
        if let Some(at) = parse_relative(rest.trim(), now) {
            return Some(at);
        }
    }
    if let Some((h, m)) = parse_hhmm(lower) {
        return today_or_tomorrow_at(h, m, now);
    }
    parse_day(lower, now)
}

const WEEKDAYS: [&str; 7] = [
    "lunes",
    "martes",
    "miércoles",
    "jueves",
    "viernes",
    "sábado",
    "domingo",
];
const MONTHS: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];

/// `hoy 18:00`, `[el] lunes 9:00`, `[el] 24/12 18:00` (lowercase): the first one after `now`.
fn parse_day(input: &str, now: i64) -> Option<i64> {
    use chrono::{Datelike, Duration, NaiveDate};
    let input = input.strip_prefix("el ").unwrap_or(input).trim_start();
    let (day, time) = input.split_once(' ')?;
    let time = time.trim_start();
    let (h, m) = parse_hhmm(time.strip_prefix("a las ").unwrap_or(time))?;
    let today = chrono::Local
        .timestamp_millis_opt(now)
        .single()?
        .date_naive();
    let plain = |s: &str| s.replace('á', "a").replace('é', "e");
    let candidates = if day == "hoy" {
        vec![today]
    } else if let Some(n) = WEEKDAYS.iter().position(|w| plain(w) == plain(day)) {
        let ahead = (n as i64 - i64::from(today.weekday().num_days_from_monday())).rem_euclid(7);
        let next = today + Duration::days(ahead);
        vec![next, next + Duration::days(7)]
    } else {
        let (d, month) = day.split_once('/')?;
        let (d, month) = (d.parse().ok()?, month.parse().ok()?);
        [today.year(), today.year() + 1]
            .into_iter()
            .filter_map(|y| NaiveDate::from_ymd_opt(y, month, d))
            .collect()
    };
    candidates
        .into_iter()
        .filter_map(|day| local_hhmm_ms(day, h, m))
        .find(|at| *at > now)
}

/// `en 30 min` / `en 1 h` / `en 30min` → absolute ms. `None` when not a valid relative form.
fn parse_relative(input: &str, now: i64) -> Option<i64> {
    let mut parts = input.split_whitespace();
    let first = parts.next()?;
    // "30" + "min", or the glued "30min".
    let digits = first.len() - first.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let (num, glued) = first.split_at(digits);
    let n: i64 = num.parse().ok()?;
    let unit = if glued.is_empty() {
        parts.next().unwrap_or("")
    } else {
        glued
    };
    let minutes = match unit {
        "m" | "min" | "mins" | "minuto" | "minutos" => n,
        "h" | "hr" | "hrs" | "hora" | "horas" => n.checked_mul(60)?,
        _ => return None,
    };
    if minutes <= 0 || parts.next().is_some() {
        return None;
    }
    now.checked_add(minutes.checked_mul(60_000)?)
}

/// `HH:MM` (also `H:MM`, `HH:MM` with a leading zero) → `(hour, minute)`.
pub fn parse_hhmm(input: &str) -> Option<(u32, u32)> {
    let (h, m) = input.trim().split_once(':')?;
    let hour: u32 = h.parse().ok()?;
    let minute: u32 = m.parse().ok()?;
    (hour <= 23 && minute <= 59).then_some((hour, minute))
}

/// Tomorrow at `hour:minute`, local time, as unix ms.
pub fn tomorrow_at(hour: u32, minute: u32, now: i64) -> Option<i64> {
    let now_dt = chrono::Local.timestamp_millis_opt(now).single()?;
    let tomorrow = now_dt.date_naive() + chrono::Duration::days(1);
    local_hhmm_ms(tomorrow, hour, minute)
}

/// Today at `hour:minute`, or tomorrow when that instant already passed.
pub fn today_or_tomorrow_at(hour: u32, minute: u32, now: i64) -> Option<i64> {
    let now_dt = chrono::Local.timestamp_millis_opt(now).single()?;
    let today = now_dt.date_naive();
    let today_ms = local_hhmm_ms(today, hour, minute)?;
    if today_ms > now {
        Some(today_ms)
    } else {
        tomorrow_at(hour, minute, now)
    }
}

fn local_hhmm_ms(date: chrono::NaiveDate, hour: u32, minute: u32) -> Option<i64> {
    let local = date.and_hms_opt(hour, minute, 0)?;
    chrono::Local
        .from_local_datetime(&local)
        .earliest()
        .map(|d| d.timestamp_millis())
}

/// The instant of a local date and time (unix ms); `None` when it does not exist.
pub fn local_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> Option<i64> {
    local_hhmm_ms(
        chrono::NaiveDate::from_ymd_opt(year, month, day)?,
        hour,
        minute,
    )
}

/// `(year, month, day, hour, minute)` of `ms`, local time.
pub fn local_parts(ms: i64) -> Option<(i32, u32, u32, u32, u32)> {
    use chrono::{Datelike, Timelike};
    let at = chrono::Local.timestamp_millis_opt(ms).single()?;
    Some((at.year(), at.month(), at.day(), at.hour(), at.minute()))
}

/// A delivery time inside a sentence: `hoy a las 14:30`, `mañana a las 09:00`, `el lunes 28 de
/// diciembre a las 09:00` (with the year when it is another one).
pub fn format_when_long(at_ms: i64, now: i64) -> String {
    use chrono::Datelike;
    let (Some(at), Some(today)) = (
        chrono::Local.timestamp_millis_opt(at_ms).single(),
        chrono::Local.timestamp_millis_opt(now).single(),
    ) else {
        return String::new();
    };
    let day = match (at.date_naive() - today.date_naive()).num_days() {
        0 => "hoy".to_string(),
        1 => "mañana".to_string(),
        _ => {
            let year = if at.year() == today.year() {
                String::new()
            } else {
                format!(" de {}", at.year())
            };
            format!(
                "el {} {} de {}{year}",
                WEEKDAYS[at.weekday().num_days_from_monday() as usize],
                at.day(),
                MONTHS[at.month0() as usize],
            )
        }
    };
    format!("{day} a las {}", format_hhmm(at_ms))
}

/// How a delivery time reads in the lists and chips: `14:30` today, `mañana 9:00` the next day,
/// `12/05 9:00` further out (local time; `now` is the injectable clock).
pub fn format_when(at_ms: i64, now: i64) -> String {
    use chrono::Timelike;
    let (Some(at), Some(today)) = (
        chrono::Local.timestamp_millis_opt(at_ms).single(),
        chrono::Local.timestamp_millis_opt(now).single(),
    ) else {
        return String::new();
    };
    let hm = format!("{:02}:{:02}", at.hour(), at.minute());
    let days = (at.date_naive() - today.date_naive()).num_days();
    match days {
        0 => hm,
        1 => format!("mañana {hm}"),
        _ => {
            use chrono::Datelike;
            format!("{:02}/{:02} {hm}", at.day(), at.month())
        }
    }
}

/// `14:30` (local time) of `at_ms`.
pub fn format_hhmm(at_ms: i64) -> String {
    use chrono::Timelike;
    match chrono::Local.timestamp_millis_opt(at_ms).single() {
        Some(dt) => format!("{:02}:{:02}", dt.hour(), dt.minute()),
        None => String::new(),
    }
}

/// The first `n` words of `text`, joined by spaces, for the list preview.
pub fn first_words(text: &str, n: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() <= n {
        return text.trim().to_string();
    }
    let mut out = words[..n].join(" ");
    out.push('…');
    out
}

// ---------------------------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------------------------

/// The on-disk list of schedules. Cheap, in-memory copy that saves on every mutation.
#[derive(Debug, Clone)]
pub struct ScheduledFile {
    path: PathBuf,
    schedules: Vec<Schedule>,
}

impl ScheduledFile {
    /// Loads `<data dir>/scheduled.json` (an empty list when it does not exist yet).
    pub fn open_default() -> Result<Self> {
        Self::open(&paths::scheduled_path()?)
    }

    /// An in-memory list that never touches the disk (used as a fallback when the data dir
    /// cannot be located).
    pub fn transient() -> Self {
        Self {
            path: PathBuf::new(),
            schedules: Vec::new(),
        }
    }

    /// Whether this list persists to a file.
    pub fn persistent(&self) -> bool {
        !self.path.as_os_str().is_empty()
    }

    /// Loads the schedules from `path`. A missing or unreadable file starts empty.
    pub fn open(path: &Path) -> Result<Self> {
        let schedules = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| StoreError::Invalid(format!("scheduled.json: {e}")))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(StoreError::io(path, e)),
        };
        Ok(Self {
            path: path.to_path_buf(),
            schedules,
        })
    }

    /// Like [`open`](Self::open), but a file that cannot be parsed is moved aside to
    /// `scheduled.json.bad` (so the next save does not destroy it) and the list starts empty.
    pub fn open_or_quarantine(path: &Path) -> Self {
        match Self::open(path) {
            Ok(file) => file,
            Err(e) => {
                log::warn!("scheduled.json unreadable, starting empty: {e}");
                let mut bad = path.as_os_str().to_owned();
                bad.push(".bad");
                let _ = std::fs::rename(path, PathBuf::from(bad));
                Self {
                    path: path.to_path_buf(),
                    schedules: Vec::new(),
                }
            }
        }
    }

    /// The schedules (any state).
    pub fn schedules(&self) -> &[Schedule] {
        &self.schedules
    }

    /// Mutable access to the schedules (the single writer holds the lock).
    pub fn schedules_mut(&mut self) -> &mut Vec<Schedule> {
        &mut self.schedules
    }

    /// Pending schedules, soonest first.
    pub fn pending(&self) -> Vec<&Schedule> {
        let mut v: Vec<&Schedule> = self
            .schedules
            .iter()
            .filter(|s| s.state == ScheduleState::Pending)
            .collect();
        v.sort_by_key(|s| s.at_ms);
        v
    }

    /// Appends `schedule` (it must carry a fresh id) and saves.
    pub fn push(&mut self, schedule: Schedule) -> Result<()> {
        self.schedules.push(schedule);
        self.save()
    }

    /// Replaces the schedule with the same id, or appends it, and saves.
    pub fn upsert(&mut self, schedule: Schedule) -> Result<()> {
        if let Some(slot) = self.schedules.iter_mut().find(|s| s.id == schedule.id) {
            *slot = schedule;
        } else {
            self.schedules.push(schedule);
        }
        self.save()
    }

    /// Removes the schedule with `id` and saves.
    pub fn remove(&mut self, id: u64) -> Result<()> {
        let before = self.schedules.len();
        self.schedules.retain(|s| s.id != id);
        if self.schedules.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// The smallest unused id (`max + 1`, or `1` for an empty list).
    pub fn next_id(&self) -> u64 {
        self.schedules.iter().map(|s| s.id).max().unwrap_or(0) + 1
    }

    /// Writes the list atomically (temp file + rename). A transient list is a no-op.
    pub fn save(&self) -> Result<()> {
        if !self.persistent() {
            return Ok(());
        }
        let json = serde_json::to_string_pretty(&self.schedules)
            .map_err(|e| StoreError::ConfigSerialize(e.to_string()))?;
        write_json_atomic(&self.path, &json)
    }
}

// ---------------------------------------------------------------------------------------------
// Shared handle (the app owns the writer; views read it through a gpui global)
// ---------------------------------------------------------------------------------------------

/// A cheaply cloneable, thread-safe handle to the schedule list.
#[derive(Clone)]
pub struct Schedules {
    inner: Arc<Mutex<ScheduledFile>>,
}

impl Schedules {
    /// Opens `<data dir>/scheduled.json`, or a transient in-memory list when the data dir is
    /// unavailable (logged, never panics).
    pub fn open_default() -> Self {
        let file = match paths::scheduled_path() {
            Ok(path) => ScheduledFile::open_or_quarantine(&path),
            Err(e) => {
                log::warn!("scheduled.json unavailable: {e}");
                ScheduledFile::transient()
            }
        };
        Self {
            inner: Arc::new(Mutex::new(file)),
        }
    }

    /// Opens the schedule list at an explicit path (tests).
    pub fn open_at(path: &Path) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Mutex::new(ScheduledFile::open(path)?)),
        })
    }

    /// A transient handle (tests and the fallback).
    pub fn transient() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ScheduledFile::transient())),
        }
    }

    /// Locks the list for reading or writing. All access happens on the UI thread, so the mutex
    /// only shares ownership, never contends.
    pub fn lock(&self) -> MutexGuard<'_, ScheduledFile> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Write `contents` atomically: temp file in the same directory, fsync, rename.
fn write_json_atomic(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|e| StoreError::io(dir, e))?;
        }
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(StoreError::io(path, e));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sched(id: u64, at: i64, state: ScheduleState) -> Schedule {
        Schedule {
            id,
            destination: Destination::Terminal { tab_id: 1 },
            text: "hola".into(),
            attachments: Vec::new(),
            at_ms: at,
            state,
            created_ms: 0,
        }
    }

    #[test]
    fn next_deadline_is_the_earliest_pending() {
        let list = [
            sched(1, 300_000, ScheduleState::Pending),
            sched(2, 100_000, ScheduleState::Pending),
            sched(3, 50_000, ScheduleState::Sent),
            sched(4, 500_000, ScheduleState::Pending),
        ];
        assert_eq!(next_deadline(&list), Some(100_000));
        assert_eq!(
            next_deadline(&[sched(1, 50_000, ScheduleState::Sent)]),
            None
        );
    }

    #[test]
    fn next_deadline_keeps_a_deadline_in_the_past() {
        // The caller wakes immediately (max(0, at - now)); it must not be dropped.
        let list = [sched(1, 10, ScheduleState::Pending)];
        assert_eq!(next_deadline(&list), Some(10));
    }

    #[test]
    fn reconcile_marks_expired_and_orphans_terminals() {
        let chat = |id, at, state| Schedule {
            destination: Destination::Chat { thread_id: 3 },
            ..sched(id, at, state)
        };
        let mut list = vec![
            chat(1, 100, ScheduleState::Pending), // due while closed -> expired
            chat(2, 9_000, ScheduleState::Pending), // future -> stays pending
            chat(3, 100, ScheduleState::Sent),    // delivered earlier -> dropped
            sched(4, 9_000, ScheduleState::Pending), // terminal, future -> orphan
            sched(5, 100, ScheduleState::Pending), // terminal, due -> orphan (not expired)
            chat(6, 100, ScheduleState::Expired), // already expired -> untouched
        ];
        assert_eq!(reconcile_on_start(&mut list, 500), (1, 2));
        let states: Vec<_> = list.iter().map(|s| s.state).collect();
        assert_eq!(
            states,
            [
                ScheduleState::Expired,
                ScheduleState::Pending,
                ScheduleState::Orphan,
                ScheduleState::Orphan,
                ScheduleState::Expired,
            ]
        );
        // Idempotent: a second start changes nothing.
        assert_eq!(reconcile_on_start(&mut list, 500), (0, 0));
    }

    #[test]
    fn due_indexes_finds_only_pending_in_the_past() {
        let list = [
            sched(1, 100, ScheduleState::Pending),
            sched(2, 900, ScheduleState::Pending),
            sched(3, 100, ScheduleState::Sent),
        ];
        assert_eq!(due_indexes(&list, 500), vec![0]);
        assert_eq!(due_indexes(&list, 1000), vec![0, 1]);
        assert!(due_indexes(&list, 0).is_empty());
    }

    #[test]
    fn parse_relative_forms() {
        assert_eq!(parse_when("en 30 min", 0), Some(1_800_000));
        assert_eq!(parse_when("en 1 h", 0), Some(3_600_000));
        assert_eq!(parse_when("en 2 horas", 0), Some(7_200_000));
        assert_eq!(parse_when("en 5 m", 0), Some(300_000));
        assert_eq!(parse_when("en 90 min", 1_000), Some(1_000 + 5_400_000));
        assert_eq!(parse_when("En 30min", 0), Some(1_800_000));
        assert_eq!(parse_when("en 1h", 0), Some(3_600_000));
        // Zero or garbage is not a time.
        assert_eq!(parse_when("en 0 min", 0), None);
        assert_eq!(parse_when("en min", 0), None);
        assert_eq!(parse_when("en 5 min más", 0), None);
        // Unknown forms.
        assert_eq!(parse_when("mañana", 0), None);
        assert_eq!(parse_when("a las 9", 0), None);
        assert_eq!(parse_when("", 0), None);
        assert_eq!(parse_when("en 1 día", 0), None);
    }

    #[test]
    fn parse_hhmm_forms() {
        assert_eq!(parse_hhmm("14:30"), Some((14, 30)));
        assert_eq!(parse_hhmm("09:05"), Some((9, 5)));
        assert_eq!(parse_hhmm("9:5"), Some((9, 5)));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("9:60"), None);
        assert_eq!(parse_hhmm("9"), None);
    }

    #[test]
    fn tomorrow_is_the_next_local_day() {
        let now = 1_768_039_200_000i64; // 2026-01-10 10:00:00 UTC
        let at = parse_when("mañana 9:00", now).unwrap();
        assert!(at > now, "always in the future");
        assert_eq!(format_hhmm(at), "09:00");
        // The local day of `at` is exactly one after the local day of `now`.
        let now_day = chrono::Local.timestamp_millis_opt(now).single().unwrap();
        let at_day = chrono::Local.timestamp_millis_opt(at).single().unwrap();
        assert_eq!(
            at_day.date_naive(),
            now_day.date_naive() + chrono::Duration::days(1)
        );
    }

    #[test]
    fn format_when_names_today_tomorrow_and_later() {
        let now = 1_768_039_200_000i64;
        let today = today_or_tomorrow_at(23, 59, now).unwrap();
        let tomorrow = tomorrow_at(9, 5, now).unwrap();
        let later = tomorrow_at(8, 0, now + 3 * 86_400_000).unwrap();
        assert!(
            format_when(today, now).ends_with("23:59") && !format_when(today, now).contains('/')
        );
        assert_eq!(format_when(tomorrow, now), "mañana 09:05");
        let l = format_when(later, now);
        assert!(l.contains('/') && l.ends_with(" 08:00"), "{l}");
    }

    #[test]
    fn parse_days() {
        // Thursday.
        let now = local_ms(2026, 12, 24, 10, 0).unwrap();
        let at = |m, d, h| local_ms(if m == 12 { 2026 } else { 2027 }, m, d, h, 0);
        for (text, want) in [
            ("hoy 18:00", at(12, 24, 18)),
            ("hoy 9:00", None),
            ("lunes 9:00", at(12, 28, 9)),
            ("el lunes a las 9:00", at(12, 28, 9)),
            ("Sabado 9:00", at(12, 26, 9)),
            // Today's weekday: today while there is time, else in a week.
            ("jueves 11:00", at(12, 24, 11)),
            ("jueves 9:00", at(12, 31, 9)),
            ("31/12 18:00", at(12, 31, 18)),
            ("2/1 18:00", at(1, 2, 18)),
            ("31/2 18:00", None),
            ("lunes", None),
            ("luna 9:00", None),
        ] {
            assert_eq!(parse_when(text, now), want, "{text}");
        }
    }

    #[test]
    fn the_long_form_names_the_day() {
        let now = local_ms(2026, 12, 24, 10, 0).unwrap();
        let say = |y, m, d| format_when_long(local_ms(y, m, d, 9, 5).unwrap(), now);
        assert_eq!(say(2026, 12, 24), "hoy a las 09:05");
        assert_eq!(say(2026, 12, 25), "mañana a las 09:05");
        assert_eq!(say(2026, 12, 28), "el lunes 28 de diciembre a las 09:05");
        assert_eq!(say(2027, 1, 5), "el martes 5 de enero de 2027 a las 09:05");
        assert_eq!(local_parts(now), Some((2026, 12, 24, 10, 0)));
    }

    #[test]
    fn attachments_are_saved_and_lists_without_them_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scheduled.json");
        std::fs::write(
            &path,
            r#"[{"id":1,"destination":{"kind":"chat","thread_id":7},"text":"a","at_ms":5,
                "state":"pending","created_ms":0}]"#,
        )
        .unwrap();
        let mut f = ScheduledFile::open(&path).unwrap();
        assert!(f.schedules()[0].attachments.is_empty());
        let gone = dir.path().join("no.pdf");
        let files = vec![path.clone(), gone.clone()];
        let s = Schedule::new(2, Destination::Chat { thread_id: 7 }, "b", 6, 0);
        f.push(s.with_attachments(files.clone())).unwrap();
        let back = ScheduledFile::open(&path).unwrap();
        assert_eq!(back.schedules()[1].attachments, files);
        assert_eq!(back.schedules()[1].missing_attachments(), [gone.as_path()]);
    }

    #[test]
    fn first_words_truncates() {
        assert_eq!(first_words("uno dos tres cuatro", 3), "uno dos tres…");
        assert_eq!(first_words("uno", 3), "uno");
        assert_eq!(first_words("  a b  ", 1), "a…");
        assert_eq!(first_words("", 3), "");
    }

    #[test]
    fn file_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scheduled.json");
        let mut f = ScheduledFile::open(&path).unwrap();
        assert!(f.schedules().is_empty());
        assert_eq!(f.next_id(), 1);

        f.push(Schedule::new(
            f.next_id(),
            Destination::Chat { thread_id: 7 },
            "hola",
            123,
            0,
        ))
        .unwrap();
        f.push(Schedule::new(
            f.next_id(),
            Destination::Terminal { tab_id: 9 },
            "adiós",
            456,
            0,
        ))
        .unwrap();
        assert_eq!(f.next_id(), 3);

        let back = ScheduledFile::open(&path).unwrap();
        assert_eq!(back.schedules(), f.schedules());
        assert_eq!(back.schedules()[0].destination.thread_id(), Some(7));
        assert_eq!(back.schedules()[1].destination.tab_id(), Some(9));

        let mut back = ScheduledFile::open(&path).unwrap();
        back.remove(1).unwrap();
        let back2 = ScheduledFile::open(&path).unwrap();
        assert_eq!(back2.schedules().len(), 1);
        assert_eq!(back2.schedules()[0].id, 2);
    }

    #[test]
    fn a_corrupt_file_is_quarantined_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scheduled.json");
        std::fs::write(&path, "{not json").unwrap();
        let mut f = ScheduledFile::open_or_quarantine(&path);
        assert!(f.schedules().is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("scheduled.json.bad")).unwrap(),
            "{not json"
        );
        f.push(Schedule::new(
            1,
            Destination::Chat { thread_id: 1 },
            "x",
            5,
            0,
        ))
        .unwrap();
        assert_eq!(ScheduledFile::open(&path).unwrap().schedules().len(), 1);
    }

    #[test]
    fn a_missing_file_starts_empty_and_corrupt_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ScheduledFile::open(&dir.path().join("nope.json"))
            .unwrap()
            .schedules()
            .is_empty());
        std::fs::write(dir.path().join("bad.json"), "{not json").unwrap();
        assert!(ScheduledFile::open(&dir.path().join("bad.json")).is_err());
    }
}
