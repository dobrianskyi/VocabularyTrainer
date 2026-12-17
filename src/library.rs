use anyhow::{Context, Result, ensure};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};
const DICTIONARY_CREDIT: &str = "FreeDict/WikDict via RivPlayer · CC BY-SA 3.0";

/// Review grade shared by words and grammar drills.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Rating {
    Again,
    Hard,
    Good,
    Easy,
}

impl Rating {
    /// FSRS rating number (1-4) for the optimizer dataset and the fuzz seed.
    pub(crate) fn number(self) -> u32 {
        match self {
            Rating::Again => 1,
            Rating::Hard => 2,
            Rating::Good => 3,
            Rating::Easy => 4,
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Rating::Again => "Ещё раз",
            Rating::Hard => "С трудом",
            Rating::Good => "Good",
            Rating::Easy => "Легко",
        }
    }
}

/// Parse a stored review rating in either language.
pub(crate) fn rating_label(label: &str) -> Result<Rating> {
    Ok(match label {
        "Ещё раз" | "Again" => Rating::Again,
        "С трудом" | "Hard" => Rating::Hard,
        "Good" => Rating::Good,
        "Легко" | "Easy" => Rating::Easy,
        _ => anyhow::bail!("Unknown review rating"),
    })
}

/// Rebuild schedules stored by older app versions with the current model.
/// Fresh rows (no history yet) keep their due time and only get the new
/// empty state.
pub(crate) fn migrate_schedules(db: &Connection) -> Result<()> {
    // Called on every reload and grade: skip the per-card work unless an
    // older schedule (or one received from an older device) is present.
    let stale: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cards WHERE CASE WHEN json_valid(schedule) THEN coalesce(json_extract(schedule,'$.scheduler_version'),0) ELSE 0 END<>2)
            OR EXISTS(SELECT 1 FROM reverse_study WHERE CASE WHEN json_valid(schedule) THEN coalesce(json_extract(schedule,'$.scheduler_version'),0) ELSE 0 END<>2)
            OR EXISTS(SELECT 1 FROM grammar_schedule WHERE CASE WHEN json_valid(schedule) THEN coalesce(json_extract(schedule,'$.scheduler_version'),0) ELSE 0 END<>2)",
        [], |r| r.get(0))?;
    if !stale {
        return Ok(());
    }
    let tx = db.unchecked_transaction()?;
    rebuild_stale_schedules(&tx)?;
    tx.commit()?;
    Ok(())
}

fn rebuild_stale_schedules(db: &Connection) -> Result<()> {
    let fsrs = scheduler(&load_weights(db));
    for (table, key, log, link) in [
        ("cards", "id", "reviews", "card"),
        ("reverse_study", "card", "reverse_reviews", "card"),
        ("grammar_schedule", "prompt", "grammar_reviews", "prompt"),
    ] {
        let select = if table == "cards" {
            format!("SELECT {key},schedule,priority FROM {table}")
        } else if table == "reverse_study" {
            format!(
                "SELECT b.{key},b.schedule,coalesce(c.priority,0) FROM {table} b LEFT JOIN cards c ON c.id=b.{key}"
            )
        } else {
            format!("SELECT {key},schedule,0 FROM {table}")
        };
        let rows: Vec<(String, Option<String>, i8)> = db
            .prepare(&select)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, schedule, _priority) in rows {
            if schedule
                .as_deref()
                .map(|s| serde_json::from_str::<Memory>(s).is_ok_and(|m| m.scheduler_version == 2))
                .unwrap_or(false)
            {
                continue;
            }
            let retention = 0.9;
            let rows: Vec<(String, i64, bool)> = db
                .prepare(&format!(
                    "SELECT rating,reviewed,CASE WHEN coalesce(json_extract(log,'$.scheduler_version'),0)<2 THEN coalesce(json_extract(log,'$.hint_used'),0) ELSE 0 END FROM {log} WHERE {link}=? ORDER BY reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),id"
                ))?
                .query_map([&id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut history = vec![];
            for (label, time, hinted) in rows {
                history.push((time, rating_label(&label)?, hinted));
            }
            if history.is_empty() {
                db.execute(
                    &format!("UPDATE {table} SET schedule=? WHERE {key}=?"),
                    params![serde_json::to_string(&Memory::default())?, id],
                )?;
                continue;
            }
            let (memory, _) = rebuild_memory(&fsrs, retention, &history, &id);
            db.execute(
                &format!("UPDATE {table} SET schedule=? WHERE {key}=?"),
                params![serde_json::to_string(&memory)?, id],
            )?;
        }
    }
    Ok(())
}

/// Stored scheduling state: FSRS memory plus the review time that the next
/// elapsed interval is measured from.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Memory {
    pub(crate) stability: f32,
    pub(crate) difficulty: f32,
    pub(crate) stability_fast: f32,
    pub(crate) last_review: Option<i64>,
    /// 0 = first learning step, 1 = second learning step, 2 = graduated.
    /// Stored schedules written before the step field existed are graduated.
    #[serde(default = "graduated_step")]
    pub(crate) step: u8,
    #[serde(default)]
    pub(crate) relearning: bool,
    #[serde(default)]
    pub(crate) interval_secs: i64,
    #[serde(default)]
    pub(crate) review_days: u32,
    #[serde(default)]
    pub(crate) scheduler_version: u8,
    #[serde(default)]
    pub(crate) created_at: Option<i64>,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            stability: 0.0,
            difficulty: 0.0,
            stability_fast: 0.0,
            last_review: None,
            step: 0,
            relearning: false,
            interval_secs: 0,
            review_days: 0,
            scheduler_version: 2,
            created_at: None,
        }
    }
}

impl Memory {
    pub(crate) fn review_interval_days(self) -> u32 {
        if self.review_days > 0 || self.step < 2 {
            self.review_days
        } else {
            (self.interval_secs / 86400).max(1) as u32
        }
    }
}

fn graduated_step() -> u8 {
    2
}

/// Anki's default study day starts at 04:00 local time. The shift is done
/// on the wall clock, so the boundary stays at 04:00 on DST change days.
pub(crate) fn study_day(at: chrono::DateTime<Utc>) -> chrono::NaiveDate {
    (at.with_timezone(&chrono::Local).naive_local() - chrono::Duration::hours(4)).date()
}

/// 04:00 local time on `date`. If a DST jump skips that hour, the first
/// existing minute after it is used instead of panicking.
pub(crate) fn rollover(date: chrono::NaiveDate) -> i64 {
    use chrono::TimeZone;
    let start = date.and_hms_opt(4, 0, 0).unwrap();
    (0..=180)
        .find_map(|minutes| {
            chrono::Local
                .from_local_datetime(&(start + chrono::Duration::minutes(minutes)))
                .earliest()
        })
        .map_or_else(|| start.and_utc().timestamp(), |t| t.timestamp())
}

pub(crate) fn day_start(at: chrono::DateTime<Utc>) -> i64 {
    rollover(study_day(at))
}

fn fraction(seed: &str) -> f32 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in seed.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0xbf58476d1ce4e5b9);
    (((hash >> 32) as f64 / (u32::MAX as f64 + 1.0)) as f32).min(1.0 - f32::EPSILON)
}

/// Integer review intervals with Anki's piecewise fuzz bounds. The seed is
/// deterministic so offline review merges reproduce the same schedule.
fn fuzz_bounds(interval: f32, minimum: u32) -> (u32, u32) {
    let minimum = minimum.min(36500);
    let interval = interval.clamp(minimum as f32, 36500.0);
    let delta = if interval < 2.5 {
        0.0
    } else {
        1.0 + 0.15 * (interval.min(7.0) - 2.5).max(0.0)
            + 0.1 * (interval.min(20.0) - 7.0).max(0.0)
            + 0.05 * (interval - 20.0).max(0.0)
    };
    let lower = ((interval - delta).round() as u32).clamp(minimum, 36500);
    let mut upper = ((interval + delta).round() as u32).clamp(minimum, 36500);
    if upper == lower && upper > 2 && upper < 36500 {
        upper += 1;
    }
    (lower, upper)
}
fn review_days(interval: f32, minimum: u32, seed: Option<&str>) -> u32 {
    let minimum = minimum.min(36500);
    let (lower, upper) = fuzz_bounds(interval, minimum);
    seed.map_or(interval.round() as u32, |s| {
        ((lower as f32 + fraction(s) * (upper + 1 - lower) as f32).floor() as u32)
            .clamp(lower, upper)
    })
    .clamp(minimum, 36500)
}

/// Run the same FSRS-6 model as stable Anki. Keep the newer Rust crate's
/// wire compatibility so an older FSRS-7 snapshot can still be imported.
pub(crate) fn scheduler(weights: &[f32]) -> fsrs::FSRS {
    fsrs::FSRS::new(weights)
        .ok()
        .filter(|f| f.version() == fsrs::ModelVersion::Fsrs6)
        .unwrap_or_else(|| fsrs::FSRS::new(&fsrs::FSRS6_DEFAULT_PARAMETERS).unwrap())
}

/// Personalized weights shared through the sync file. Invalid or missing
/// rows mean Anki FSRS-6 defaults.
pub(crate) fn load_weights(db: &Connection) -> Vec<f32> {
    if !personalized(db) {
        return vec![];
    }
    let text: Option<String> = db
        .query_row("SELECT params FROM fsrs_weights WHERE id=1", [], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten();
    let weights: Vec<f32> = text
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    if weights.is_empty()
        || fsrs::FSRS::new(&weights).map_or(true, |f| f.version() != fsrs::ModelVersion::Fsrs6)
    {
        vec![]
    } else {
        weights
    }
}

/// Device-local switch for personal FSRS weights (on by default).
pub(crate) fn personalized(db: &Connection) -> bool {
    db.query_row("SELECT personalize FROM fsrs_options WHERE id=1", [], |r| {
        r.get(0)
    })
    .unwrap_or(true)
}

/// Recompute stability and difficulty from the full history with the
/// current weights, as Anki does after optimizing. Due dates and intervals
/// stay as scheduled ("reschedule" is not applied).
pub(crate) fn recompute_memory(db: &Connection) -> Result<()> {
    let fsrs = scheduler(&load_weights(db));
    let tx = db.unchecked_transaction()?;
    for (table, key, log, link) in [
        ("cards", "id", "reviews", "card"),
        ("reverse_study", "card", "reverse_reviews", "card"),
        ("grammar_schedule", "prompt", "grammar_reviews", "prompt"),
    ] {
        let rows: Vec<(String, String)> = tx
            .prepare(&format!(
                "SELECT {key},schedule FROM {table} WHERE schedule IS NOT NULL"
            ))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, schedule) in rows {
            let Ok(mut memory) = serde_json::from_str::<Memory>(&schedule) else {
                continue;
            };
            let history: Vec<(i64, Rating, bool)> = tx
                .prepare_cached(&format!(
                    "SELECT rating,reviewed,CASE WHEN coalesce(json_extract(log,'$.scheduler_version'),0)<2 THEN coalesce(json_extract(log,'$.hint_used'),0) ELSE 0 END FROM {log} WHERE {link}=? ORDER BY reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),id"))?
                .query_map([&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter_map(|(label, time, hinted)| Some((time, rating_label(&label).ok()?, hinted)))
                .collect();
            if history.is_empty() {
                continue;
            }
            let (rebuilt, _) = rebuild_memory(&fsrs, 0.9, &history, &id);
            memory.stability = rebuilt.stability;
            memory.difficulty = rebuilt.difficulty;
            memory.stability_fast = rebuilt.stability_fast;
            tx.execute(
                &format!("UPDATE {table} SET schedule=? WHERE {key}=?"),
                params![serde_json::to_string(&memory)?, id],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Advance one memory state. Returns the new state, the absolute due time
/// and a minimal review log (only the hint flag is ever read back).
pub(crate) fn schedule_review(
    fsrs: &fsrs::FSRS,
    state: Option<Memory>,
    now: chrono::DateTime<Utc>,
    rating: Rating,
    hinted: bool,
    retention: f32,
    seed: &str,
) -> Result<(Memory, i64, serde_json::Value)> {
    let (memory, due) = advance(fsrs, state, now, rating, hinted, retention, Some(seed))?;
    let previous = state.filter(|m| m.last_review.is_some());
    let kind = previous.map_or("learning", |m| {
        if m.relearning {
            "relearning"
        } else if m.step >= 2 {
            "review"
        } else {
            "learning"
        }
    });
    Ok((
        memory,
        due,
        serde_json::json!({
            "hint_used": hinted, "scheduler_version": 2, "review_kind": kind,
            "previous_interval_secs": previous.map_or(60, |m| m.interval_secs),
            "interval_secs": memory.interval_secs, "rating": rating.number(),
            "study_day": study_day(now).to_string()
        }),
    ))
}

fn advance(
    fsrs: &fsrs::FSRS,
    state: Option<Memory>,
    now: chrono::DateTime<Utc>,
    rating: Rating,
    hinted: bool,
    retention: f32,
    seed: Option<&str>,
) -> Result<(Memory, i64)> {
    let created_at = state.and_then(|m| m.created_at);
    // Ratings keep their Anki meaning. A hint never silently changes a grade.
    let _ = hinted;
    let state = state.filter(|m| m.last_review.is_some());
    let step = state.map_or(0, |m| m.step);
    let elapsed = state.and_then(|m| m.last_review).map_or(0, |t| {
        (study_day(now) - study_day(chrono::DateTime::from_timestamp(t, 0).unwrap()))
            .num_days()
            .max(0) as u32
    });
    let prior_memory = state.map(|m| fsrs::MemoryState {
        stability: m.stability,
        difficulty: m.difficulty,
        stability_fast: m.stability_fast,
    });
    let states = fsrs.next_states(prior_memory, retention, elapsed)?;
    let item = match rating {
        Rating::Again => &states.again,
        Rating::Hard => &states.hard,
        Rating::Good => &states.good,
        Rating::Easy => &states.easy,
    };
    let previous_days = state.map_or(0, |m| (m.interval_secs / 86400).max(0) as u32);
    let minimum = |interval: f32| {
        let rounded = interval.round() as u32;
        if rounded > previous_days {
            previous_days + 1
        } else {
            // Do not force interval growth when the model predicts a decrease.
            let (_, upper) = fuzz_bounds(interval, 1);
            if previous_days <= upper {
                previous_days
            } else {
                1
            }
        }
        .max(1)
    };
    let hard = review_days(states.hard.interval, minimum(states.hard.interval), seed);
    let good = review_days(
        states.good.interval,
        minimum(states.good.interval).max(hard + 1),
        seed,
    );
    let easy = review_days(
        states.easy.interval,
        minimum(states.easy.interval).max(good + 1),
        seed,
    );
    let review_interval = match rating {
        Rating::Again => 1,
        Rating::Hard => hard,
        Rating::Good => good,
        Rating::Easy => easy,
    };
    let learning_easy = review_days(
        states.easy.interval,
        review_days(states.good.interval, 1, seed) + 1,
        seed,
    );
    let was_relearning = state.is_some_and(|m| m.relearning);
    let (next_step, relearning, mut seconds) = if step >= 2 && rating == Rating::Again {
        (0, true, 600)
    } else if step >= 2 {
        (2, false, review_interval as i64 * 86400)
    } else if was_relearning {
        match rating {
            Rating::Again => (0, true, 600),
            Rating::Hard => (0, true, 900),
            Rating::Good => (2, false, review_days(item.interval, 1, seed) as i64 * 86400),
            Rating::Easy => (2, false, learning_easy as i64 * 86400),
        }
    } else {
        match (step, rating) {
            (_, Rating::Again) => (0, false, 60),
            (0, Rating::Hard) => (0, false, 330),
            (_, Rating::Hard) => (1, false, 600),
            (0, Rating::Good) => (1, false, 600),
            (_, Rating::Good) => (2, false, review_days(item.interval, 1, seed) as i64 * 86400),
            (_, Rating::Easy) => (2, false, learning_easy as i64 * 86400),
        }
    };
    // Review cards are due by study day, not exactly 24 hours after the answer.
    let due = if next_step >= 2 {
        rollover(study_day(now) + chrono::Duration::days(seconds / 86400))
    } else {
        let next_start = rollover(study_day(now) + chrono::Duration::days(1));
        let raw = now.timestamp() + seconds;
        if raw >= next_start {
            let due_date = study_day(chrono::DateTime::from_timestamp(raw, 0).unwrap());
            seconds = (due_date - study_day(now)).num_days() * 86400;
            rollover(due_date)
        } else {
            let extra = (seconds as f32 * 0.25).min(300.).floor() as i64;
            raw + seed.map_or(0, |s| (fraction(s) * extra as f32).floor() as i64)
        }
    };

    let memory = Memory {
        stability: item.memory.stability,
        difficulty: item.memory.difficulty,
        stability_fast: item.memory.stability_fast,
        last_review: Some(now.timestamp()),
        step: next_step,
        relearning,
        interval_secs: seconds,
        review_days: if next_step >= 2 {
            (seconds / 86400) as u32
        } else if relearning && rating == Rating::Again {
            states.again.interval.round().max(1.) as u32
        } else if relearning {
            state.map_or(1, |m| m.review_days.max(1))
        } else {
            0
        },
        scheduler_version: 2,
        created_at,
    };
    Ok((memory, due))
}

/// Preview the four next intervals without changing the stored state.
/// Uses no fuzz, so the labels stay stable while the real dues spread.
pub(crate) fn preview_intervals(
    fsrs: &fsrs::FSRS,
    state: Option<Memory>,
    now: chrono::DateTime<Utc>,
    retention: f32,
    hinted: bool,
) -> Result<[i64; 4]> {
    let mut intervals = [0; 4];
    for (slot, rating) in
        intervals
            .iter_mut()
            .zip([Rating::Again, Rating::Hard, Rating::Good, Rating::Easy])
    {
        let (memory, due) = advance(fsrs, state, now, rating, hinted, retention, None)?;
        *slot = if memory.interval_secs >= 86400 {
            memory.interval_secs
        } else {
            (due - now.timestamp()).max(0)
        };
    }
    Ok(intervals)
}

/// Learning step stored with the schedule: 0 = new, 1 = second step,
/// 2 = graduated. Rows without a state count as new in their direction.
fn step_of(schedule: Option<&str>) -> u8 {
    schedule
        .and_then(|s| serde_json::from_str::<Memory>(s).ok())
        .map_or(0, |m: Memory| m.step)
}
/// Rebuild a memory state by replaying a timeline with the current model.
/// Used once for schedules stored by older app versions; the fuzz seed of
/// each step matches what grading stored, so replay converges everywhere.
pub(crate) fn rebuild_memory(
    fsrs: &fsrs::FSRS,
    retention: f32,
    history: &[(i64, Rating, bool)],
    key: &str,
) -> (Memory, i64) {
    let mut state = None;
    let mut due = 0;
    for &(reviewed, grade, hinted) in history {
        let grade = if hinted && grade != Rating::Again {
            Rating::Hard
        } else {
            grade
        };
        let at = chrono::DateTime::from_timestamp(reviewed, 0).unwrap_or_else(chrono::Utc::now);
        let seed = format!("{key}:{reviewed}:{grade:?}");
        if let Ok((memory, next_due, _)) =
            schedule_review(fsrs, state, at, grade, hinted, retention, &seed)
        {
            state = Some(memory);
            due = next_due;
        }
    }
    (state.unwrap_or_default(), due)
}

pub fn data_root() -> Result<PathBuf> {
    #[cfg(target_os = "android")]
    return crate::mobile::root();
    #[cfg(not(target_os = "android"))]
    Ok(std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or(PathBuf::from(std::env::var_os("HOME").context("HOME")?).join(".local/share")))
}
#[derive(Clone, Default)]
pub struct Entry {
    pub id: String,
    pub word: String,
    pub meaning: String,
    pub en: String,
    pub ru: String,
    pub priority: i8,
    pub due: i64,
    pub reviews: i64,
    pub reverse: bool,
    pub other_reviews: i64,
    pub other_due: Option<i64>,
    /// Last answer in the other direction: siblings are buried for the day.
    pub other_last_review: Option<i64>,
    pub views: i64,
    #[allow(dead_code)] // read by sync tests
    pub last_failed: bool,
    pub last_review: Option<i64>,
    pub context: String,
    pub examples: Vec<(String, String, String)>,
    pub pos: String,
    pub pronunciation: String,
    pub dictionary_example: Option<(String, String)>,
    pub context_ru: String,
    pub other_contexts: Vec<(String, String)>,
    pub rank: Option<u32>,
    pub credit: String,
    pub step: u8,
    /// When the word was added (Anki's new-card order): the stored creation
    /// time, else the first review in any direction, else the initial due.
    pub added: i64,
}
#[derive(Default)]
pub(crate) struct WordKnowledge {
    familiar: HashSet<String>,
    learning: HashSet<String>,
    learning_phrases: HashSet<String>,
}

impl WordKnowledge {
    fn mark_learning(&mut self, word: String) {
        if word.contains(' ') {
            self.learning_phrases.insert(word);
        } else {
            self.learning.insert(word);
        }
    }

    pub(crate) fn load(db: &Connection) -> Result<Self> {
        // An uncertain sense takes precedence if the same spelling has several cards.
        let mut stmt = db.prepare(
            "SELECT c.word, coalesce(
            (SELECT rating IN ('Good','Легко','Easy') AND coalesce(json_extract(log,'$.hint_used'),0)=0
             FROM active_word_history WHERE card=c.id ORDER BY reviewed DESC,seq DESC LIMIT 1),0)
            FROM cards c",
        )?;
        let mut profile = Self::default();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))? {
            let (word, familiar) = row?;
            if familiar {
                profile.familiar.insert(word);
            } else {
                profile.mark_learning(word);
            }
        }
        for word in db
            .prepare("SELECT DISTINCT word FROM discovery_answers WHERE learn=0 AND reverse=(SELECT reverse FROM presentation_settings)")?
            .query_map([], |r| r.get::<_, String>(0))?
        {
            profile.familiar.insert(word?);
        }
        Ok(profile)
    }
}

pub(crate) fn migrate_word_goal(db: &Connection) -> Result<()> {
    let sql: String = db.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='presentation_settings'",
        [],
        |r| r.get(0),
    )?;
    if !sql.contains("frequency_goal") {
        db.execute_batch("ALTER TABLE presentation_settings ADD COLUMN frequency_goal INTEGER NOT NULL DEFAULT 1000 CHECK(frequency_goal IN (1000,2000,3000,4000,5000))")?;
    }
    let sql: String = db.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='discovery_answers'",
        [],
        |r| r.get(0),
    )?;
    // Each list change rewrites the ranks of saved cards and answers.
    if !sql.contains("BETWEEN 1 AND 20000") {
        let tx = db.unchecked_transaction()?;
        tx.execute_batch("DROP VIEW IF EXISTS study_cards; DROP VIEW IF EXISTS active_round_plan; DROP VIEW IF EXISTS active_word_history;
            CREATE TABLE presentation_settings_new(id INTEGER PRIMARY KEY CHECK(id=1), reverse INTEGER NOT NULL DEFAULT 0, frequency_goal INTEGER NOT NULL DEFAULT 1000 CHECK(frequency_goal IN (1000,2000,3000,4000,5000,6000,7000,8000,9000,10000,11000,12000,13000,14000,15000,16000,17000,18000,19000,20000)));
            INSERT INTO presentation_settings_new SELECT id,reverse,frequency_goal FROM presentation_settings;
            DROP TABLE presentation_settings;
            ALTER TABLE presentation_settings_new RENAME TO presentation_settings;
            CREATE TABLE discovery_answers_new(word TEXT NOT NULL, reverse INTEGER NOT NULL CHECK(reverse IN (0,1)), learn INTEGER NOT NULL CHECK(learn IN (0,1)), rank INTEGER NOT NULL CHECK(rank BETWEEN 1 AND 20000), checked_at INTEGER NOT NULL, PRIMARY KEY(word,reverse));
            INSERT INTO discovery_answers_new SELECT word,reverse,learn,rank,checked_at FROM discovery_answers;
            DROP TABLE discovery_answers;
            ALTER TABLE discovery_answers_new RENAME TO discovery_answers;")?;
        tx.execute_batch(include_str!("schema.sql"))?;
        let cards = tx
            .prepare("SELECT id,word FROM cards")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, word) in cards {
            tx.execute(
                "UPDATE cards SET rank=? WHERE id=?",
                params![
                    crate::coverage::frequency_position(&word).map(|rank| rank as i64),
                    id
                ],
            )?;
        }
        let answers = tx
            .prepare("SELECT word,reverse FROM discovery_answers")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (word, reverse) in answers {
            if let Some(rank) = crate::coverage::frequency_position(&word) {
                tx.execute(
                    "UPDATE discovery_answers SET rank=? WHERE word=? AND reverse=?",
                    params![rank as i64, word, reverse],
                )?;
            }
        }
        tx.commit()?;
    }
    rerank_if_list_changed(db)
}

/// Stored ranks follow the bundled frequency list. When the list changes
/// (curation, folded forms), every card and Discover answer is re-ranked
/// once; history and schedules are untouched. Removed words keep no rank.
fn rerank_if_list_changed(db: &Connection) -> Result<()> {
    let list = crate::coverage::frequency();
    let fingerprint = format!(
        "{:016x}:{}",
        list.bytes()
            .fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64)
                .wrapping_mul(0x100000001b3)),
        list.lines().count()
    );
    db.execute_batch("CREATE TABLE IF NOT EXISTS frequency_list(id INTEGER PRIMARY KEY CHECK(id=1), fingerprint TEXT NOT NULL)")?;
    let stored: Option<String> = db
        .query_row(
            "SELECT fingerprint FROM frequency_list WHERE id=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if stored.as_deref() == Some(fingerprint.as_str()) {
        return Ok(());
    }
    let tx = db.unchecked_transaction()?;
    let cards = tx
        .prepare("SELECT id,word FROM cards")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, word) in cards {
        let rank = crate::coverage::frequency_position(&word).map(|rank| rank as i64);
        tx.execute(
            "UPDATE cards SET rank=? WHERE id=? AND rank IS NOT ?",
            params![rank, id, rank],
        )?;
    }
    let answers = tx
        .prepare("SELECT word,reverse FROM discovery_answers")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (word, reverse) in answers {
        if let Some(rank) = crate::coverage::frequency_position(&word) {
            tx.execute(
                "UPDATE discovery_answers SET rank=? WHERE word=? AND reverse=? AND rank<>?",
                params![rank as i64, word, reverse, rank as i64],
            )?;
        }
    }
    tx.execute("INSERT INTO frequency_list(id,fingerprint) VALUES(1,?) ON CONFLICT(id) DO UPDATE SET fingerprint=excluded.fingerprint", [&fingerprint])?;
    tx.commit()?;
    Ok(())
}

pub struct Library {
    pub db: Connection,
    examples_db: Connection,
    #[cfg(not(target_os = "android"))]
    assets: PathBuf,
    pub lexicon: crate::lexicon::Lexicon,
    ranks: HashMap<String, usize>,
    pub ipa: Pronunciations,
}
#[cfg(not(target_os = "android"))]
struct TranslationState {
    running: std::sync::atomic::AtomicBool,
    finished: std::sync::atomic::AtomicBool,
    error: std::sync::Mutex<Option<String>>,
}
#[cfg(not(target_os = "android"))]
static TRANSLATION: TranslationState = TranslationState {
    running: std::sync::atomic::AtomicBool::new(false),
    finished: std::sync::atomic::AtomicBool::new(false),
    error: std::sync::Mutex::new(None),
};
/// Background translation outcome since the last call: (new rows written,
/// error message).
#[cfg(not(target_os = "android"))]
pub fn translation_status() -> (bool, Option<String>) {
    use std::sync::atomic::Ordering;
    (
        TRANSLATION.finished.swap(false, Ordering::SeqCst),
        TRANSLATION.error.lock().unwrap().take(),
    )
}

/// Run the local Bergamot model through node. stdin, stdout and stderr are
/// served by separate threads (no pipe deadlock), and the process is killed
/// on any error or after a timeout proportional to the batch.
#[cfg(not(target_os = "android"))]
fn translate(script: &Path, dir: &Path, sentences: &[String]) -> Result<Vec<String>> {
    use std::{
        io::{Read, Write},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    ensure!(
        dir.join("worker.js").is_file(),
        "Local translation model not found in {}",
        dir.display()
    );
    let mut child = Command::new("node")
        .arg(script)
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("node is required for local translation")?;
    let input = serde_json::to_vec(sentences)?;
    let mut stdin = child.stdin.take().context("stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let mut stdout = child.stdout.take().context("stdout")?;
    let reader = std::thread::spawn(move || {
        let mut v = Vec::new();
        stdout.read_to_end(&mut v).map(|_| v)
    });
    let mut stderr = child.stderr.take().context("stderr")?;
    let errors = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = stderr.read_to_end(&mut v);
        v
    });
    let limit = Duration::from_secs(60 + 2 * sentences.len() as u64).min(Duration::from_secs(900));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Local translation timed out after {} s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let written = writer
        .join()
        .map_err(|_| anyhow::anyhow!("translation input thread failed"))?;
    let output = reader
        .join()
        .map_err(|_| anyhow::anyhow!("translation output thread failed"))??;
    let stderr = errors.join().unwrap_or_default();
    ensure!(
        status.success(),
        "Mozilla translation failed: {}",
        String::from_utf8_lossy(&stderr)
    );
    written.context("Writing to the translator failed")?;
    let translated: Vec<String> = serde_json::from_slice(&output)?;
    ensure!(
        translated.len() == sentences.len() && translated.iter().all(|s| !s.trim().is_empty()),
        "Mozilla returned an incomplete translation"
    );
    Ok(translated)
}

/// Leech row: card id, word, meaning, lapses, paused.
pub type Leech = (String, String, String, i64, bool);
/// Entries of levels A1–B1 at the top of the list: the words every example may
/// use (scripts/check-examples.py applies the same limit).
pub(crate) const SIMPLE_WORDS: usize = 3346;
/// card, reverse, event, old schedule, old due, old reviews, reverse existed, created.
type UndoRow = (String, bool, String, Option<String>, i64, i64, bool, i64);
/// IPA with the Russian-letter reading ("/həˈləʊ/ · хэло́у"), asked from the
/// dictionary database on demand instead of loading 80,000 entries at start.
pub struct Pronunciations {
    db: Connection,
    cache: std::cell::RefCell<HashMap<String, Option<String>>>,
}
impl Pronunciations {
    fn open() -> Result<Self> {
        Ok(Self { db: crate::dictionary::open()?, cache: Default::default() })
    }
    pub fn get(&self, word: &str) -> Option<String> {
        if let Some(found) = self.cache.borrow().get(word) {
            return found.clone();
        }
        let found = self
            .db
            .prepare_cached("SELECT ipa||CASE WHEN ru<>'' THEN ' · '||ru ELSE '' END FROM pronunciation WHERE word=?")
            .ok()
            .and_then(|mut s| s.query_row([word], |r| r.get(0)).ok());
        self.cache.borrow_mut().insert(word.to_owned(), found.clone());
        found
    }
    #[cfg(test)]
    pub fn contains_key(&self, word: &str) -> bool {
        self.get(word).is_some()
    }
}
/// One example of a word in a key tense (assets/tense-examples.tsv).
#[derive(Clone, Debug)]
pub(crate) struct TenseExample {
    pub tense: String,
    pub en: String,
    pub ru: String,
    pub why: String,
    pub meaning: String,
    /// statement, negative or question.
    pub kind: String,
}
/// Wanted share of each sentence type among the examples a learner sees.
pub(crate) const KIND_SHARE: [(&str, f64); 3] = [("statement", 0.6), ("negative", 0.2), ("question", 0.2)];
/// Each shown example multiplies older counts by this: about the last 50 count.
const KIND_DECAY: f64 = 0.98;
/// statement, negative or question, the same rule as scripts/check-tense-examples.py.
pub(crate) fn sentence_kind(en: &str) -> &'static str {
    if en.trim_end().ends_with('?') {
        return "question";
    }
    let low = format!(" {} ", en.to_lowercase().replace('’', "'"));
    let negative = low.contains("n't")
        || low
            .split(|c: char| !c.is_alphabetic())
            .any(|w| matches!(w, "not" | "never" | "nobody" | "nothing" | "nowhere"))
        || low.contains(" no one ");
    if negative { "negative" } else { "statement" }
}
pub(crate) fn kind_label(kind: &str) -> &'static str {
    match kind {
        "negative" => "отрицание",
        "question" => "вопрос",
        _ => "",
    }
}
/// Order in which a card walks through the tenses.
pub(crate) const TENSE_ORDER: [&str; 9] =
    ["past", "now", "perfect", "will", "pastcont", "goingto", "arrange", "pastperf", "perfcont"];
pub(crate) fn tense_name(tag: &str) -> &'static str {
    match tag {
        "past" => "Past Simple",
        "now" => "Present Continuous",
        "perfect" => "Present Perfect",
        "pastcont" => "Past Continuous",
        "will" => "Future with will",
        "goingto" => "Be going to",
        "arrange" => "Present Continuous · arrangement",
        "pastperf" => "Past Perfect",
        "perfcont" => "Present Perfect Continuous",
        _ => "",
    }
}
pub(crate) const TENSE_CREDIT: &str = "VocabularyTrainer · tense example";
pub(crate) const AUTHORED_CREDIT: &str = "VocabularyTrainer · authored example";
/// Anki's default leech threshold.
pub const LEECH_LAPSES: i64 = 8;
pub(crate) fn normalize(s: &str) -> String {
    s.to_lowercase()
        .replace('ё', "е")
        .replace('’', "'")
        .replace('\u{301}', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
impl Library {
    pub fn open(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        // Unit tests open many temporary libraries and keep the dictionary in memory.
        #[cfg(not(test))]
        crate::dictionary::use_folder(root);
        let db = Connection::open(root.join("trainer.sqlite3"))?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        let migration = db.unchecked_transaction()?;
        migration.execute_batch(include_str!("schema.sql"))?;
        // Device-local, deliberately excluded from sync snapshots. A sync clears
        // this row before merging, making undo strictly pre-sync.
        migration.execute_batch(
            "CREATE TABLE IF NOT EXISTS last_grade_undo(
            id INTEGER PRIMARY KEY CHECK(id=1), card TEXT NOT NULL, reverse INTEGER NOT NULL,
            event TEXT NOT NULL, old_schedule TEXT, old_due INTEGER NOT NULL,
            old_reviews INTEGER NOT NULL, reverse_existed INTEGER NOT NULL,
            created INTEGER NOT NULL);",
        )?;
        if !migration.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('study_settings') WHERE name='new_limit')",[],|r|r.get::<_,bool>(0))? {
            migration.execute_batch("ALTER TABLE study_settings ADD COLUMN new_limit INTEGER NOT NULL DEFAULT 3 CHECK(new_limit BETWEEN 0 AND 9999)")?;
        }
        if !migration.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('study_settings') WHERE name='recall_goal')",[],|r|r.get::<_,bool>(0))? {
            migration.execute_batch("ALTER TABLE study_settings ADD COLUMN recall_goal INTEGER NOT NULL DEFAULT 5 CHECK(recall_goal BETWEEN 1 AND 50);
                UPDATE study_settings SET daily_limit=max(daily_limit,200),new_limit=CASE WHEN new_limit=3 THEN 15 ELSE new_limit END")?;
        }
        for (name, declaration) in [
            (
                "learn_ahead",
                "INTEGER NOT NULL DEFAULT 0 CHECK(learn_ahead IN (0,120,300,1200))",
            ),
            ("daily_bonus", "INTEGER NOT NULL DEFAULT 0"),
            ("new_bonus", "INTEGER NOT NULL DEFAULT 0"),
            ("bonus_day", "TEXT NOT NULL DEFAULT ''"),
        ] {
            if !migration.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('study_settings') WHERE name='{name}')"),
                [],
                |r| r.get::<_, bool>(0),
            )? {
                migration.execute_batch(&format!("ALTER TABLE study_settings ADD COLUMN {name} {declaration}"))?;
            }
        }
        // Limits used to stop at 100; Anki allows up to 9999 per day.
        let settings: String = migration.query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='study_settings'",
            [],
            |r| r.get(0),
        )?;
        if settings.contains("AND 100)") {
            migration.execute_batch("CREATE TABLE study_settings_new(
                    id INTEGER PRIMARY KEY CHECK(id=1), daily_limit INTEGER NOT NULL CHECK(daily_limit BETWEEN 1 AND 9999),
                    daily_bonus INTEGER NOT NULL DEFAULT 0, new_bonus INTEGER NOT NULL DEFAULT 0,
                    bonus_day TEXT NOT NULL DEFAULT '',
                    new_limit INTEGER NOT NULL DEFAULT 3 CHECK(new_limit BETWEEN 0 AND 9999),
                    recall_goal INTEGER NOT NULL DEFAULT 5 CHECK(recall_goal BETWEEN 1 AND 50),
                    learn_ahead INTEGER NOT NULL DEFAULT 0 CHECK(learn_ahead IN (0,120,300,1200)));
                INSERT INTO study_settings_new(id,daily_limit,daily_bonus,new_bonus,bonus_day,new_limit,recall_goal)
                    SELECT id,daily_limit,daily_bonus,new_bonus,bonus_day,new_limit,recall_goal FROM study_settings;
                DROP TABLE study_settings;
                ALTER TABLE study_settings_new RENAME TO study_settings;")?;
        }
        migration.execute("UPDATE study_settings SET daily_bonus=0,new_bonus=0,bonus_day='' WHERE bonus_day<>date('now','localtime','-4 hours')", [])?;
        migration.commit()?;
        migrate_word_goal(&db)?;
        migrate_schedules(&db)?;
        #[cfg(not(target_os = "android"))]
        let assets = std::env::var_os("VT_ASSETS")
            .map(PathBuf::from)
            .or_else(|| option_env!("VT_SYSTEM_ASSETS").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"));
        let examples_db = crate::dictionary::open()?;
        let ranks = crate::coverage::frequency()
            .lines()
            .enumerate()
            .map(|(i, w)| (w.into(), i + 1))
            .collect();
        let lib = Self {
            #[cfg(not(target_os = "android"))]
            assets,
            lexicon: crate::lexicon::Lexicon::load()?,
            db,
            examples_db,
            ranks,
            ipa: Pronunciations::open()?,
        };
        crate::discovery::complete_pending(&lib)?;
        Ok(lib)
    }
    /// IPA and, when the dictionary has it for exactly this IPA, a reading in
    /// Russian letters (hello: /həˈləʊ/, хэло́у).
    pub fn reading(&self, word: &str, ipa: &str) -> (String, Option<String>) {
        let ipa = ipa.split(" · ").next().unwrap_or(ipa);
        let russian = self.ipa.get(&normalize(word)).and_then(|full| {
            full.split_once(" · ")
                .filter(|(known, ru)| *known == ipa && !ru.is_empty())
                .map(|(_, ru)| ru.to_owned())
        });
        (ipa.to_owned(), russian)
    }
    pub fn displayed_rank(&self, word: &str) -> Option<u32> {
        let word = word.to_lowercase().replace('’', "'");
        let rank = self
            .ranks
            .get(&word)
            .or_else(|| self.ranks.get(crate::coverage::frequency_head(&word)))
            .or_else(|| {
                let (base, suffix) = word.split_at(word.find('\'')?);
                let expanded = match suffix {
                    "'m" | "'re" | "'s" => "be",
                    "'ve" => "have",
                    "'ll" => "will",
                    "'d" => "would",
                    "'t" => "not",
                    _ => return None,
                };
                Some(self.ranks.get(base)?.max(self.ranks.get(expanded)?))
            })?;
        Some(*rank as u32)
    }
    fn frequency_rank(&self, token: &str) -> Option<usize> {
        let w = token.to_lowercase().replace('’', "'");
        // "don't" is split into "don" + "t" by callers: restore the auxiliary.
        let stem = w.strip_suffix("n't").or_else(|| {
            w.strip_suffix('n').filter(|s| {
                matches!(
                    *s,
                    "do" | "does"
                        | "did"
                        | "is"
                        | "are"
                        | "was"
                        | "were"
                        | "has"
                        | "have"
                        | "had"
                        | "could"
                        | "would"
                        | "should"
                )
            })
        });
        let basic = crate::coverage::is_function_word(&w).then_some(1);
        [
            Some(w.as_str()),
            Some(crate::coverage::frequency_head(&w)),
            stem,
            stem.map(crate::coverage::frequency_head),
            self.lexicon.pos_lemma(&w, None),
            self.lexicon.pos_lemma(&w, Some("verb")),
            Some(match w.as_str() {
                "m" | "re" | "s" => "be",
                "ve" => "have",
                "d" => "would",
                "ll" => "will",
                "t" => "not",
                other => other,
            }),
        ]
        .into_iter()
        .flatten()
        .filter_map(|form| self.ranks.get(form))
        .min()
        .copied()
        .or(basic)
    }
    // Lower scores favour green-band words and a greater share of demonstrated vocabulary.
    pub(crate) fn support_words(
        &self,
        en: &str,
        word: &str,
        knowledge: &WordKnowledge,
    ) -> Option<(usize, usize)> {
        if en.split_whitespace().count() > 12 {
            return None;
        }
        let target = self.lexicon.span(en, word, false)?;
        let mut blue = 0;
        let mut inferred = 0;
        let mut total = 0;
        for fragment in [&en[..target.start], &en[target.end..]] {
            if knowledge
                .learning_phrases
                .iter()
                .any(|phrase| self.lexicon.span(fragment, phrase, false).is_some())
            {
                return None;
            }
            for token in fragment
                .split(|c: char| !c.is_alphabetic())
                .filter(|s| !s.is_empty())
            {
                let lower = token.to_lowercase();
                let forms = [
                    Some(lower.as_str()),
                    self.lexicon.pos_lemma(&lower, None),
                    self.lexicon.pos_lemma(&lower, Some("verb")),
                ];
                if forms
                    .iter()
                    .flatten()
                    .any(|w| knowledge.learning.contains(*w))
                {
                    return None;
                }
                let rank = self.frequency_rank(&lower)?;
                if rank > SIMPLE_WORDS {
                    return None;
                }
                let familiar = forms
                    .iter()
                    .flatten()
                    .any(|w| knowledge.familiar.contains(*w));
                if !familiar {
                    inferred += 1;
                    blue += usize::from(rank > crate::study::band_range(0).end);
                }
                total += 1;
            }
        }
        Some((
            blue,
            (100 * inferred as u32)
                .checked_div(total as u32)
                .unwrap_or(100) as _,
        ))
    }
    /// Tense examples of a word whose meaning shares a variant with `meaning`,
    /// in teaching order: (tense tag, en, ru, why, meaning).
    pub(crate) fn tense_examples(&self, word: &str, meaning: &str) -> Result<Vec<TenseExample>> {
        let wanted: Vec<String> = meaning.split([',', ';']).map(normalize).filter(|v| !v.is_empty()).collect();
        let mut stmt = self.examples_db.prepare_cached(
            "SELECT tense,en,ru,why,meaning,kind FROM tense_examples WHERE word=?1 COLLATE NOCASE ORDER BY id")?;
        let mut rows: Vec<TenseExample> = stmt
            .query_map([word], |r| Ok(TenseExample {
                tense: r.get(0)?, en: r.get(1)?, ru: r.get(2)?, why: r.get(3)?, meaning: r.get(4)?, kind: r.get(5)?,
            }))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|t| t.meaning.split([',', ';']).map(normalize).any(|v| wanted.contains(&v)))
            .collect();
        rows.sort_by_key(|t| TENSE_ORDER.iter().position(|o| *o == t.tense).unwrap_or(usize::MAX));
        Ok(rows)
    }
    /// The tense example a card is showing, found by its English sentence.
    pub(crate) fn tense_note(&self, word: &str, en: &str) -> Option<TenseExample> {
        let mut stmt = self.examples_db.prepare_cached(
            "SELECT tense,en,ru,why,meaning,kind FROM tense_examples WHERE word=?1 COLLATE NOCASE AND en=?2").ok()?;
        stmt.query_row([word, en], |r| Ok(TenseExample {
            tense: r.get(0)?, en: r.get(1)?, ru: r.get(2)?, why: r.get(3)?, meaning: r.get(4)?, kind: r.get(5)?,
        })).ok()
    }
    /// After a successful answer the card moves on to another example: the
    /// authored ones, then one per tense, round and round. The sentence type
    /// (statement, negative, question) is the one the learner has seen least
    /// lately compared with KIND_SHARE, so negatives and questions come up
    /// regularly. A sentence from a video or written by the user is kept.
    pub fn rotate_example(&self, e: &Entry) -> Result<bool> {
        let part = (!e.pos.is_empty()).then_some(e.pos.as_str());
        let mut cycle: Vec<(String, String, String, &'static str)> = self
            .curated_for_part(&e.word, &e.meaning, part)?
            .map(|(en, ru)| {
                let kind = sentence_kind(&en);
                (en, ru, AUTHORED_CREDIT.to_owned(), kind)
            })
            .collect();
        for t in self.tense_examples(&e.word, &e.meaning)? {
            let kind = match t.kind.as_str() {
                "negative" => "negative",
                "question" => "question",
                _ => "statement",
            };
            cycle.push((t.en, t.ru, TENSE_CREDIT.to_owned(), kind));
        }
        let Some(current) = cycle.iter().position(|(en, ..)| *en == e.en) else {
            return Ok(false);
        };
        if cycle.len() < 2 {
            return Ok(false);
        }
        // Candidates in cycle order after the current sentence.
        let after: Vec<usize> = (1..cycle.len()).map(|i| (current + i) % cycle.len()).collect();
        let weights: HashMap<String, f64> = self
            .db
            .prepare("SELECT kind,weight FROM example_mix")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let total: f64 = weights.values().sum::<f64>() + 1.;
        let wanted = KIND_SHARE
            .iter()
            .filter(|(kind, _)| after.iter().any(|&i| cycle[i].3 == *kind))
            .max_by(|a, b| {
                let deficit = |(kind, share): &(&str, f64)| share * total - weights.get(*kind).copied().unwrap_or(0.);
                deficit(a).total_cmp(&deficit(b))
            })
            .map(|(kind, _)| *kind);
        let of_kind: Vec<usize> = after.iter().copied().filter(|&i| Some(cycle[i].3) == wanted).collect();
        let turn: i64 = self
            .db
            .query_row("SELECT turn FROM example_turns WHERE card=?", [&e.id], |r| r.get(0))
            .optional()?
            .unwrap_or(0);
        // Walk this type's examples in their fixed order, one step per move.
        let mut ordered: Vec<usize> = (0..cycle.len()).filter(|i| of_kind.contains(i)).collect();
        if ordered.is_empty() {
            ordered = after.clone();
        }
        let next = ordered[turn.rem_euclid(ordered.len() as i64) as usize];
        let (en, ru, credit, kind) = &cycle[next];
        let tx = self.db.unchecked_transaction()?;
        tx.execute("UPDATE cards SET en=?,ru=?,credit=? WHERE id=?", params![en, ru, credit, e.id])?;
        tx.execute(
            "INSERT INTO example_turns(card,turn) VALUES(?,1) ON CONFLICT(card) DO UPDATE SET turn=turn+1",
            [&e.id],
        )?;
        tx.execute("UPDATE example_mix SET weight=weight*?", [KIND_DECAY])?;
        tx.execute(
            "INSERT INTO example_mix(kind,weight) VALUES(?,1) ON CONFLICT(kind) DO UPDATE SET weight=weight+1",
            [kind],
        )?;
        tx.commit()?;
        Ok(true)
    }
    /// The read-only bundled dictionary database.
    pub(crate) fn dictionary_db(&self) -> &Connection {
        &self.examples_db
    }
    /// Indexed lookup in the bundled SQLite database. Exact spelling wins;
    /// an ambiguous case-insensitive match is not guessed.
    pub(crate) fn authored_rows(
        &self,
        word: &str,
    ) -> Result<Vec<(String, String, String, String)>> {
        let mut stmt = self.examples_db.prepare_cached(
            "SELECT word,pos,meaning,en,ru FROM examples WHERE word=?1 COLLATE NOCASE AND source=0 ORDER BY id")?;
        let rows: Vec<(String, String, String, String, String)> = stmt
            .query_map([word], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let exact = rows.iter().any(|r| r.0 == word);
        let variants: HashSet<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        if !exact && variants.len() != 1 {
            return Ok(vec![]);
        }
        Ok(rows
            .into_iter()
            .filter(|r| !exact || r.0 == word)
            .map(|(_, pos, meaning, en, ru)| (pos, meaning, en, ru))
            .collect())
    }
    pub(crate) fn curated(
        &self,
        word: &str,
        meaning: &str,
    ) -> Result<std::vec::IntoIter<(String, String)>> {
        self.curated_for_part(word, meaning, None)
    }
    pub(crate) fn curated_for_part(
        &self,
        word: &str,
        meaning: &str,
        part: Option<&str>,
    ) -> Result<std::vec::IntoIter<(String, String)>> {
        let mut results = Vec::new();
        for (pos, m, en, ru) in self.authored_rows(word)? {
            if part.is_some_and(|expected| pos != expected) {
                continue;
            }
            if normalize(&m) == normalize(meaning)
                || meaning.split([',', ';']).any(|part| {
                    m.split([',', ';']).any(|candidate| {
                        !candidate.trim().is_empty() && normalize(candidate) == normalize(part)
                    })
                })
            {
                results.push((en, ru));
            }
        }
        let mut stmt = self.examples_db.prepare_cached(
            "SELECT word,meaning,en,ru,source,pos FROM examples WHERE word=?1 COLLATE NOCASE AND source>0 ORDER BY source,id")?;
        let pairs = stmt.query_map([word], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        for row in pairs {
            let (w, m, en, ru, source, pos) = row?;
            if part.is_some_and(|expected| !pos.is_empty() && pos != expected) {
                continue;
            }
            if w == word
                && if source == 1 {
                    meaning.split([',', ';']).any(|part| part.trim() == m)
                } else {
                    normalize(&m) == normalize(meaning)
                }
            {
                results.push((en, ru));
            }
        }
        Ok(results.into_iter())
    }

    pub fn suggest(
        &self,
        w: &str,
        m: &str,
        source: &str,
    ) -> Result<Vec<(String, String, String, bool)>> {
        self.suggest_with_knowledge(w, m, source, &WordKnowledge::load(&self.db)?, None)
    }
    fn suggest_with_knowledge(
        &self,
        w: &str,
        m: &str,
        source: &str,
        knowledge: &WordKnowledge,
        explicit_part: Option<&str>,
    ) -> Result<Vec<(String, String, String, bool)>> {
        let _ = (source, knowledge);
        let stored_part: Option<String> = self
            .db
            .query_row(
                "SELECT pos FROM dictionary_entries WHERE word=? AND meaning=? AND pos<>''",
                params![normalize(w), normalize(m)],
                |r| r.get(0),
            )
            .optional()?;
        let part = explicit_part
            .filter(|s| !s.is_empty())
            .or(stored_part.as_deref())
            .or_else(|| self.lexicon.sense(w, m).map(|sense| sense.pos.as_str()));
        let mut seen = HashSet::new();
        Ok(self
            .curated_for_part(w, m, part)?
            .filter(|(en, _)| seen.insert(en.clone()))
            .take(12)
            .map(|(en, ru)| {
                (
                    en.to_owned(),
                    ru.to_owned(),
                    "VocabularyTrainer · authored example".to_owned(),
                    true,
                )
            })
            .collect())
    }
    /// Alternative practice sentences for the same word and meaning,
    /// excluding the one already on the card. Same pool as the Edit screen.
    pub fn example_alts(
        &self,
        word: &str,
        meaning: &str,
        context: &str,
        current: &str,
        part: Option<&str>,
    ) -> Result<Vec<(String, String, String)>> {
        Ok(self
            .suggest_with_knowledge(
                word,
                meaning,
                context,
                &WordKnowledge::load(&self.db)?,
                part,
            )?
            .into_iter()
            .filter(|(en, _, _, _)| en != current)
            .map(|(en, ru, c, _)| (en, ru, c))
            .collect())
    }
    pub fn save(&self, e: &Entry) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        self.save_in(&tx, e)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn save_in(&self, tx: &rusqlite::Transaction<'_>, e: &Entry) -> Result<String> {
        let (w, m) = (normalize(&e.word), normalize(&e.meaning));
        ensure!(
            !w.is_empty() && !m.is_empty(),
            "Enter a word and its meaning"
        );
        ensure!(
            e.en.trim().is_empty() == e.ru.trim().is_empty(),
            "Enter both the English and Russian sentence"
        );
        let id = if e.id.is_empty() {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM cards WHERE word=? AND meaning=?",
                    params![w, m],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                id
            } else {
                let id: String =
                    tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
                tx.execute("INSERT INTO cards(id,word,meaning,en,ru,credit,schedule,due,rank) VALUES(?,?,?,?,?,?,?,?,?)",params![id,w,m,e.en.trim(),e.ru.trim(),e.credit,serde_json::to_string(&Memory { created_at: Some(Utc::now().timestamp()), ..Memory::default() })?,Utc::now().timestamp(),self.ranks.get(&w).map(|r| *r as i64)])?;
                id
            }
        } else {
            tx.execute(
                "UPDATE cards SET en=?,ru=?,credit=? WHERE id=?",
                params![e.en.trim(), e.ru.trim(), e.credit, e.id],
            )?;
            e.id.clone()
        };
        if !e.context.trim().is_empty() {
            tx.execute(
                "INSERT OR IGNORE INTO contexts VALUES(?,?)",
                params![id, e.context.trim()],
            )?;
        }
        Ok(id)
    }

    fn prepare_dictionary(&self, words: &[(String, String)]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for (word, meaning) in words {
            let Some(sense) = self.lexicon.sense(word, meaning) else {
                continue;
            };
            // Dictionary senses carry no example: examples are authored pairs.
            tx.execute("INSERT OR IGNORE INTO dictionary_entries(word,meaning,pos,ipa,en,ru) VALUES(?,?,?,?,'','')",
                params![normalize(word),normalize(meaning),sense.pos,sense.ipa])?;
        }
        tx.commit()?;
        let missing = self
            .db
            .prepare("SELECT DISTINCT en FROM dictionary_entries WHERE ru='' AND en<>''")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        if missing.is_empty() {
            return Ok(());
        }
        #[cfg(target_os = "android")]
        return crate::mobile::schedule_translation();
        #[cfg(not(target_os = "android"))]
        {
            if !self.model_dir()?.join("worker.js").is_file() {
                return Ok(());
            }
            self.schedule_translation()
        }
    }
    pub fn refresh_dictionary(&self) -> Result<()> {
        let words = self
            .db
            .prepare(
                "SELECT word,meaning FROM cards EXCEPT SELECT word,meaning FROM dictionary_entries",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.prepare_dictionary(&words)?;
        let rows = self
            .db
            .prepare("SELECT id,word,meaning,en,ru,credit FROM cards")?
            .query_map([], |r| {
                Ok(Entry {
                    id: r.get(0)?,
                    word: r.get(1)?,
                    meaning: r.get(2)?,
                    en: r.get(3)?,
                    ru: r.get(4)?,
                    credit: r.get(5)?,
                    ..Default::default()
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let knowledge = WordKnowledge::load(&self.db)?;
        let mut changed = HashSet::new();
        for mut e in rows {
            let word_only =
                normalize(&e.en) == normalize(&e.word) && normalize(&e.ru) == normalize(&e.meaning);
            // Authored sentences follow the bundled dictionary: a sentence that
            // is still in it (including one chosen with the arrows) is kept;
            // one from an older dictionary is replaced by the current first
            // example of the same meaning, with its extra examples. History
            // and the card identity are untouched.
            if e.credit == AUTHORED_CREDIT && !word_only && !e.en.is_empty() {
                let pool: Vec<(String, String)> = self.curated(&e.word, &e.meaning)?.collect();
                if pool.is_empty() || pool.iter().any(|(en, ru)| *en == e.en && *ru == e.ru) {
                    continue;
                }
                // Prefer an example that contains the card's own meaning, so
                // the highlight still works when the dictionary lists variants.
                let (en, ru) = pool
                    .iter()
                    .find(|(_, ru)| self.lexicon.span(ru, &e.meaning, true).is_some())
                    .unwrap_or(&pool[0])
                    .clone();
                let tx = self.db.unchecked_transaction()?;
                let updated = tx.execute(
                    "UPDATE cards SET en=?,ru=? WHERE id=? AND en=? AND ru=? AND credit=?",
                    params![en, ru, e.id, e.en, e.ru, AUTHORED_CREDIT],
                )?;
                let extras: Vec<(String, String)> = tx
                    .prepare("SELECT en,ru FROM lesson_examples WHERE card=? AND credit=?")?
                    .query_map(params![e.id, AUTHORED_CREDIT], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                for (x_en, x_ru) in extras {
                    if !pool.iter().any(|(en, ru)| *en == x_en && *ru == x_ru) {
                        tx.execute(
                            "DELETE FROM lesson_examples WHERE card=? AND en=?",
                            params![e.id, x_en],
                        )?;
                    }
                }
                tx.commit()?;
                if updated > 0 {
                    changed.insert(e.id);
                }
                continue;
            }
            // A tense example stays while the dictionary still has it; one that
            // was removed gives way to the first authored example again.
            if e.credit == TENSE_CREDIT {
                if self.tense_note(&e.word, &e.en).is_some() {
                    continue;
                }
                if let Some((en, ru)) = self.curated(&e.word, &e.meaning)?.next() {
                    let updated = self.db.execute(
                        "UPDATE cards SET en=?,ru=?,credit=? WHERE id=? AND en=? AND credit=?",
                        params![en, ru, AUTHORED_CREDIT, e.id, e.en, TENSE_CREDIT],
                    )?;
                    if updated > 0 {
                        changed.insert(e.id);
                    }
                }
                continue;
            }
            let generated = !e.credit.is_empty()
                || self
                    .curated(&e.word, &e.meaning)?
                    .any(|pair| pair == (e.en.clone(), e.ru.clone()));
            if e.en.is_empty()
                || word_only
                || e.credit.to_lowercase().contains("tatoeba")
                || (generated
                    && (self.support_words(&e.en, &e.word, &knowledge).is_none()
                        || !self
                            .lexicon
                            .matches_example_part(&e.en, &e.word, &e.meaning)))
            {
                let old = (e.en.clone(), e.ru.clone(), e.credit.clone());
                self.pick_sentence(&mut e, &knowledge)?;
                // A failed lookup must not erase a previously useful non-Tatoeba sentence.
                let replacement_is_word_only = normalize(&e.en) == normalize(&e.word)
                    && normalize(&e.ru) == normalize(&e.meaning);
                if !word_only
                    && replacement_is_word_only
                    && !old.2.to_lowercase().contains("tatoeba")
                {
                    continue;
                }
                if (e.en.as_str(), e.ru.as_str(), e.credit.as_str())
                    == (old.0.as_str(), old.1.as_str(), old.2.as_str())
                {
                    continue;
                }
                let updated = self.db.execute(
                    "UPDATE cards SET en=?,ru=?,credit=? WHERE id=? AND en=? AND ru=? AND credit=?",
                    params![e.en, e.ru, e.credit, e.id, old.0, old.1, old.2],
                )?;
                if updated > 0 {
                    changed.insert(e.id);
                }
            }
        }
        if !changed.is_empty() {
            self.enrich_examples(
                self.rows()?
                    .into_iter()
                    .filter(|e| changed.contains(&e.id))
                    .collect(),
            )?;
        }
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    pub fn import(&self) -> Result<(usize, usize)> {
        let mut added = 0;
        let mut transferred = 0;
        for folder in ["rivplayer", "rvideoplayer"] {
            let path = data_root()?.join(folder).join("library.sqlite3");
            if !path.is_file() {
                continue;
            }
            let source =
                Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            source.busy_timeout(std::time::Duration::from_secs(3))?;
            if !source.table_exists(None, "study_words")? {
                continue;
            }
            let mut stmt = source.prepare("SELECT word,translation,sentence FROM study_words")?;
            let pending = stmt
                .query_map([], |r| {
                    Ok(Entry {
                        word: r.get(0)?,
                        meaning: r.get(1)?,
                        context: r.get(2)?,
                        ..Default::default()
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            self.prepare_dictionary(
                &pending
                    .iter()
                    .map(|e| (e.word.clone(), e.meaning.clone()))
                    .collect::<Vec<_>>(),
            )?;
            let mut knowledge = WordKnowledge::load(&self.db)?;
            for e in &pending {
                let word = normalize(&e.word);
                if !knowledge.familiar.contains(&word)
                    || !self.db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM cards WHERE word=? AND meaning=?)",
                        params![word, normalize(&e.meaning)],
                        |r| r.get::<_, bool>(0),
                    )?
                {
                    knowledge.mark_learning(word);
                }
            }
            for mut e in pending {
                if e.word.trim().is_empty() || e.meaning.trim().is_empty() {
                    continue;
                }
                if self.store_word(&mut e, &knowledge)? {
                    added += 1;
                }
                // A retry after interruption reuses the committed card and context.
                transferred += source.execute(
                    "DELETE FROM study_words WHERE word=? AND translation=? AND sentence=?",
                    params![e.word, e.meaning, e.context],
                )?;
            }
        }
        Ok((transferred, added))
    }
    pub(crate) fn pick_sentence(&self, e: &mut Entry, knowledge: &WordKnowledge) -> Result<()> {
        let word = normalize(&e.word);
        let meaning = normalize(&e.meaning);
        let stored_part: Option<String> = self
            .db
            .query_row(
                "SELECT pos FROM dictionary_entries WHERE word=? AND meaning=? AND pos<>''",
                params![word, meaning],
                |r| r.get(0),
            )
            .optional()?;
        let part = (!e.pos.is_empty())
            .then_some(e.pos.as_str())
            .or(stored_part.as_deref())
            .or_else(|| {
                self.lexicon
                    .sense(&word, &meaning)
                    .map(|sense| sense.pos.as_str())
            });
        if let Some((en, ru)) = self.curated_for_part(&word, &meaning, part)?.next() {
            e.en = en.to_owned();
            e.ru = ru.to_owned();
            e.credit = "VocabularyTrainer · authored example".to_owned();
            return Ok(());
        }
        let dictionary = self
            .db
            .query_row(
                "SELECT en,ru FROM dictionary_entries WHERE word=? AND meaning=? AND ru<>''",
                params![word, meaning],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let mut candidates = Vec::new();
        if let Some((en, ru)) = dictionary
            && self.lexicon.matches_example_part(&en, &word, &meaning)
        {
            candidates.push((en, ru, DICTIONARY_CREDIT.to_owned()));
        }
        let best = candidates
            .into_iter()
            .filter_map(|pair| {
                self.support_words(&pair.0, &word, knowledge)
                    .map(|blue| ((blue, pair.0.split_whitespace().count().abs_diff(5)), pair))
            })
            .min_by_key(|(score, _)| *score);
        (e.en, e.ru, e.credit) = best
            .map(|(_, p)| p)
            .unwrap_or_else(|| (word, meaning, String::new()));
        Ok(())
    }
    fn store_word(&self, e: &mut Entry, knowledge: &WordKnowledge) -> Result<bool> {
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE word=? AND meaning=?)",
            params![normalize(&e.word), normalize(&e.meaning)],
            |r| r.get(0),
        )?;
        if !exists {
            self.pick_sentence(e, knowledge)?;
        }
        self.save(e)?;
        Ok(!exists)
    }
    pub(crate) fn add_manual_word(
        &self,
        word: &str,
        meaning: &str,
        pos: &str,
        en: &str,
        ru: &str,
    ) -> Result<(String, bool)> {
        let word = normalize(word);
        let meaning = normalize(meaning);
        ensure!(
            !word.is_empty() && !meaning.is_empty(),
            "Enter a word and its meaning"
        );
        ensure!(
            en.trim().is_empty() == ru.trim().is_empty(),
            "Enter both example sentences, or leave both empty"
        );
        let exists: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE word=? AND meaning=?)",
            params![word, meaning],
            |r| r.get(0),
        )?;
        let mut e = Entry {
            word: word.clone(),
            meaning: meaning.clone(),
            pos: pos.to_owned(),
            en: if en.trim().is_empty() {
                word.clone()
            } else {
                en.trim().into()
            },
            ru: if ru.trim().is_empty() {
                meaning.clone()
            } else {
                ru.trim().into()
            },
            ..Default::default()
        };
        if !exists && en.trim().is_empty() {
            self.pick_sentence(&mut e, &WordKnowledge::load(&self.db)?)?;
        }
        let tx = self.db.unchecked_transaction()?;
        let id = self.save_in(&tx, &e)?;
        tx.execute("INSERT OR IGNORE INTO dictionary_entries(word,meaning,pos,ipa,en,ru) VALUES(?,?,?,'',?,?)",params![word,meaning,pos,en.trim(),ru.trim()])?;
        tx.commit()?;
        Ok((id, !exists))
    }
    pub fn add_dictionary_word(&self, word: &str, meaning: &str) -> Result<(String, bool)> {
        // An authored meaning (from the dictionary page) brings its own example.
        let authored = if self.lexicon.sense(word, meaning).is_none() {
            self.authored_rows(word)?
                .into_iter()
                .find(|(_, m, _, _)| normalize(m) == normalize(meaning))
        } else {
            None
        };
        if let Some((pos, _, en, ru)) = authored {
            let mut entry = Entry {
                word: normalize(word),
                meaning: meaning.into(),
                pos,
                en,
                ru,
                credit: AUTHORED_CREDIT.into(),
                ..Default::default()
            };
            let added = self.store_word(&mut entry, &WordKnowledge::load(&self.db)?)?;
            let id = self
                .rows()?
                .into_iter()
                .find(|e| e.word == normalize(word) && normalize(&e.meaning) == normalize(meaning))
                .context("Saved card unavailable")?
                .id;
            return Ok((id, added));
        }
        if self.lexicon.sense(word, meaning).is_none() {
            let (pos, en, ru): (String, String, String) = self.db.query_row(
                "SELECT pos,en,ru FROM dictionary_entries WHERE word=? AND meaning=?",
                params![normalize(word), normalize(meaning)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            return self.add_manual_word(word, meaning, &pos, &en, &ru);
        }
        self.prepare_dictionary(&[(word.to_owned(), meaning.to_owned())])?;
        let mut entry = Entry {
            word: word.into(),
            meaning: meaning.into(),
            ..Default::default()
        };
        let added = self.store_word(&mut entry, &WordKnowledge::load(&self.db)?)?;
        let entry = self
            .rows()?
            .into_iter()
            .find(|e| e.word == word && e.meaning == meaning)
            .context("Saved card unavailable")?;
        let id = entry.id.clone();
        self.enrich_examples(vec![entry])?;
        // A dictionary-only word can still be studied when no sentence is available.
        self.db.execute(
            "UPDATE cards SET en=word,ru=meaning WHERE id=? AND en='' AND ru=''",
            [&id],
        )?;
        Ok((id, added))
    }
    pub fn rows(&self) -> Result<Vec<Entry>> {
        migrate_schedules(&self.db)?;
        let mut stmt = self.db.prepare(
            "SELECT id,word,meaning,en,ru,priority,due,reviews,
            coalesce((SELECT sentence FROM contexts WHERE card=c.id ORDER BY rowid LIMIT 1),''),
            rank,credit,views,(SELECT max(reviewed) FROM active_word_history WHERE card=c.id),
            coalesce((SELECT rating IN ('Ещё раз','Again') FROM active_word_history WHERE card=c.id
                ORDER BY reviewed DESC,seq DESC LIMIT 1),0),reverse,other_reviews,other_due,
            CASE WHEN c.reverse THEN (SELECT max(reviewed) FROM reviews WHERE card=c.id)
                ELSE (SELECT max(reviewed) FROM reverse_reviews WHERE card=c.id) END,
            (SELECT coalesce(json_extract(o.schedule,'$.created_at'),
                (SELECT min(reviewed) FROM word_history WHERE card=o.id),
                CASE WHEN o.reviews=0 THEN o.due END,0) FROM cards o WHERE o.id=c.id)
            FROM study_cards c ORDER BY priority DESC,coalesce(rank,11001),due,seq",
        )?;
        let card_steps: HashMap<String, u8> = self
            .db
            .prepare("SELECT id,schedule FROM cards")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(id, schedule)| (id, step_of(Some(&schedule))))
            .collect();
        let reverse_steps: HashMap<String, u8> = self
            .db
            .prepare("SELECT card,schedule FROM reverse_study")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(id, schedule)| (id, step_of(schedule.as_deref())))
            .collect();
        let mut entries: Vec<Entry> = stmt
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let reverse: bool = r.get(14)?;
                let step = if reverse {
                    reverse_steps.get(&id).copied().unwrap_or(0)
                } else {
                    card_steps.get(&id).copied().unwrap_or(2)
                };
                Ok(Entry {
                    id,
                    word: r.get(1)?,
                    meaning: r.get(2)?,
                    en: r.get(3)?,
                    ru: r.get(4)?,
                    priority: r.get(5)?,
                    due: r.get(6)?,
                    reviews: r.get(7)?,
                    context: r.get(8)?,
                    rank: r.get(9)?,
                    credit: r.get(10)?,
                    views: r.get(11)?,
                    last_review: r.get(12)?,
                    last_failed: r.get(13)?,
                    reverse,
                    other_reviews: r.get(15)?,
                    other_due: r.get(16)?,
                    other_last_review: r.get(17)?,
                    added: r.get(18)?,
                    step,
                    ..Default::default()
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut extras = self
            .db
            .prepare("SELECT en,ru,credit FROM lesson_examples WHERE card=? ORDER BY rowid")?;
        let mut translations = self.db.prepare("SELECT sentence,coalesce(ru,'') FROM contexts LEFT JOIN video_translations USING(sentence) WHERE card=? ORDER BY contexts.rowid")?;
        let mut dictionary = self
            .db
            .prepare("SELECT pos,ipa,en,ru FROM dictionary_entries WHERE word=? AND meaning=?")?;
        let knowledge = WordKnowledge::load(&self.db)?;
        for e in &mut entries {
            if let Some((pos, ipa, en, ru)) = dictionary
                .query_row(params![e.word, e.meaning], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .optional()?
            {
                e.pos = pos;
                e.pronunciation = ipa;
                if !ru.is_empty()
                    && en != e.en
                    && self.lexicon.matches_example_part(&en, &e.word, &e.meaning)
                    && self.support_words(&en, &e.word, &knowledge).is_some()
                {
                    e.dictionary_example = Some((en, ru));
                }
            }
            e.examples = extras
                .query_map([&e.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            e.examples.retain(|(en, _, credit)| {
                !credit.to_lowercase().contains("tatoeba")
                    && (credit == "VocabularyTrainer · authored example"
                        || (self.support_words(en, &e.word, &knowledge).is_some()
                            && self.lexicon.matches_example_part(en, &e.word, &e.meaning)))
            });
            let mut contexts = translations.query_map([&e.id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            if let Some(first) = contexts.next() {
                (e.context, e.context_ru) = first?;
            }
            e.other_contexts = contexts.collect::<rusqlite::Result<_>>()?;
        }
        Ok(entries)
    }
    /// Interval preview for the four rating buttons, in seconds from now,
    /// plus the learning step the card is on. All four grades remain available.
    pub(crate) fn rating_preview(
        &self,
        e: &Entry,
        hinted: bool,
    ) -> Result<(u8, Vec<(Rating, i64)>)> {
        let weights = load_weights(&self.db);
        let fsrs = scheduler(&weights);
        let schedule: Option<String> = if e.reverse {
            self.db
                .query_row(
                    "SELECT schedule FROM reverse_study WHERE card=?",
                    [&e.id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten()
        } else {
            Some(
                self.db
                    .query_row("SELECT schedule FROM cards WHERE id=?", [&e.id], |r| {
                        r.get(0)
                    })?,
            )
        };
        let state = schedule
            .as_deref()
            .and_then(|s| serde_json::from_str::<Memory>(s).ok());
        let step = state.map_or(0, |m| m.step);
        let retention = 0.9;
        let now = Utc::now();
        let intervals = preview_intervals(&fsrs, state, now, retention, hinted)?;
        let ratings = [Rating::Again, Rating::Hard, Rating::Good, Rating::Easy];
        Ok((step, ratings.into_iter().zip(intervals).collect()))
    }
    pub fn enrich(&self) -> Result<()> {
        self.refresh_dictionary()?;
        self.enrich_examples(self.rows()?)?;
        self.translate_contexts()
    }
    fn enrich_examples(&self, entries: Vec<Entry>) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let knowledge = WordKnowledge::load(&self.db)?;
        for e in entries {
            let gloss = normalize(&e.meaning);
            let mut curated = self
                .curated_for_part(
                    &e.word,
                    &gloss,
                    (!e.pos.is_empty()).then_some(e.pos.as_str()),
                )?
                .filter(|(en, _)| self.support_words(en, &e.word, &knowledge).is_some())
                .collect::<Vec<_>>();
            let mut primary = e.en.clone();
            // Repair the previous importer's known noun/verb mismatch only for its original pair.
            let old_blame = e.word == "blame"
                && gloss == "вина"
                && primary == "I blame Tom for that."
                && e.ru == "Я виню в этом Тома."
                && !e.credit.is_empty();
            if (primary.is_empty() || old_blame) && !curated.is_empty() {
                let (en, ru) = curated.remove(0);
                tx.execute(
                    "UPDATE cards SET en=?,ru=?,credit='' WHERE id=?",
                    params![en, ru, e.id],
                )?;
                primary = en;
            }
            if !e.examples.is_empty() {
                continue;
            }
            let mut pairs = curated
                .into_iter()
                .map(|(en, ru)| (en.to_owned(), ru.to_owned(), String::new()))
                .collect::<Vec<_>>();
            if pairs.len() < 2 {
                pairs.extend(
                    self.suggest_with_knowledge(
                        &e.word,
                        &e.meaning,
                        "",
                        &knowledge,
                        (!e.pos.is_empty()).then_some(e.pos.as_str()),
                    )?
                    .into_iter()
                    .filter(|(en, ru, _, _)| {
                        self.lexicon.span(en, &e.word, false).is_some()
                            && self.lexicon.span(ru, &gloss, true).is_some()
                            && en.split_whitespace().count() <= 12
                    })
                    .map(|(en, ru, c, _)| (en, ru, c)),
                );
            }
            for (en, ru, c) in pairs
                .into_iter()
                .filter(|(en, _, _)| en != &primary && en != &e.context)
                .take(3)
            {
                tx.execute(
                    "INSERT OR IGNORE INTO lesson_examples VALUES(?,?,?,?)",
                    params![e.id, en, ru, c],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(target_os = "android")]
    fn translate_contexts(&self) -> Result<()> {
        crate::mobile::schedule_translation()
    }
    #[cfg(not(target_os = "android"))]
    fn translate_contexts(&self) -> Result<()> {
        let pending: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM contexts WHERE sentence <> '' AND sentence NOT IN (SELECT sentence FROM video_translations))", [], |r| r.get(0))?;
        if !pending {
            return Ok(());
        }
        let dir = self.model_dir()?;
        ensure!(
            dir.join("worker.js").is_file(),
            "Local translation model not found in {}",
            dir.display()
        );
        self.schedule_translation()
    }
    #[cfg(not(target_os = "android"))]
    fn model_dir(&self) -> Result<PathBuf> {
        Ok(std::env::var_os("VT_BERGAMOT")
            .map(PathBuf::from)
            .unwrap_or(data_root()?.join("rivplayer-experiments/bergamot-en-ru")))
    }
    /// Translate missing dictionary examples and video sentences in a
    /// background thread with its own connection, like the Android client.
    /// The UI picks up results through `translation_status`.
    #[cfg(not(target_os = "android"))]
    fn schedule_translation(&self) -> Result<()> {
        use std::sync::atomic::Ordering;
        if TRANSLATION.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let path = PathBuf::from(self.db.path().context("database path")?);
        let script = self.assets.join("translate.cjs");
        let dir = self.model_dir()?;
        std::thread::spawn(move || {
            let result = (|| -> Result<bool> {
                let db = Connection::open(&path)?;
                db.busy_timeout(std::time::Duration::from_secs(10))?;
                let mut wrote = false;
                // New work may arrive while a batch is running.
                for _ in 0..3 {
                    let dictionary: Vec<String> = db
                        .prepare(
                            "SELECT DISTINCT en FROM dictionary_entries WHERE ru='' AND en<>''",
                        )?
                        .query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    let contexts: Vec<String> = db
                        .prepare("SELECT DISTINCT sentence FROM contexts WHERE sentence <> '' AND sentence NOT IN (SELECT sentence FROM video_translations)")?
                        .query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    if dictionary.is_empty() && contexts.is_empty() {
                        break;
                    }
                    let all: Vec<String> = dictionary.iter().chain(&contexts).cloned().collect();
                    let translated = translate(&script, &dir, &all)?;
                    let (dictionary_ru, contexts_ru) = translated.split_at(dictionary.len());
                    let tx = db.unchecked_transaction()?;
                    for (en, ru) in dictionary.iter().zip(dictionary_ru) {
                        tx.execute(
                            "UPDATE dictionary_entries SET ru=? WHERE en=? AND ru=''",
                            params![ru.trim(), en],
                        )?;
                    }
                    for (en, ru) in contexts.iter().zip(contexts_ru) {
                        tx.execute(
                            "INSERT OR IGNORE INTO video_translations VALUES(?,?)",
                            params![en, ru.trim()],
                        )?;
                    }
                    tx.commit()?;
                    wrote = true;
                }
                Ok(wrote)
            })();
            match result {
                Ok(wrote) => {
                    if wrote {
                        TRANSLATION.finished.store(true, Ordering::SeqCst);
                    }
                }
                Err(e) => *TRANSLATION.error.lock().unwrap() = Some(format!("{e:#}")),
            }
            TRANSLATION.running.store(false, Ordering::SeqCst);
        });
        Ok(())
    }
    /// All answers, including Again and repeated learning steps (Anki Today).
    pub fn daily_progress(&self) -> Result<(u32, u32)> {
        let start = day_start(Utc::now());
        Ok(self.db.query_row("SELECT daily_limit+CASE WHEN bonus_day=date('now','localtime','-4 hours') THEN daily_bonus ELSE 0 END,
            (SELECT count(*) FROM word_history WHERE reviewed>=?1) FROM study_settings WHERE id=1",
            [start], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }
    /// Limit admissions, independently of how many short learning steps follow.
    pub fn review_budget(&self) -> Result<(u32, u32)> {
        let (limit, _) = self.daily_progress()?;
        let events = crate::statistics::review_events(&self.db, crate::statistics::Scope::All)?;
        let start = day_start(Utc::now());
        let mut introduced = HashSet::new();
        let used = events
            .iter()
            .filter(|e| {
                if e.at < start {
                    return false;
                }
                if e.kind == crate::statistics::ReviewKind::Review {
                    return true;
                }
                e.first && introduced.insert(e.key.clone())
            })
            .count() as u32;
        Ok((limit, used))
    }
    pub fn new_progress(&self) -> Result<(u32, u32)> {
        Ok(self.db.query_row("SELECT new_limit+CASE WHEN bonus_day=date('now','localtime','-4 hours') THEN new_bonus ELSE 0 END,(SELECT count(*) FROM (SELECT min(reviewed) AS first FROM word_history GROUP BY card,reverse) WHERE first>=unixepoch('now','localtime','-4 hours','start of day','+4 hours','utc') AND first<unixepoch('now','localtime','-4 hours','start of day','+1 day','+4 hours','utc')) FROM study_settings WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?)))?)
    }
    pub fn new_bonus_today(&self) -> Result<u32> {
        self.db.execute(
            "UPDATE study_settings SET daily_bonus=0,new_bonus=0,bonus_day='' WHERE bonus_day<>date('now','localtime','-4 hours')",
            [],
        )?;
        Ok(self.db.query_row(
            "SELECT CASE WHEN bonus_day=date('now','localtime','-4 hours') THEN new_bonus ELSE 0 END FROM study_settings WHERE id=1",
            [],
            |r| r.get(0),
        )?)
    }
    pub fn add_more_words_today(&self, count: u32) -> Result<()> {
        self.db.execute(
            "UPDATE study_settings SET daily_bonus=CASE WHEN bonus_day=date('now','localtime','-4 hours') THEN daily_bonus+? ELSE ? END,
                new_bonus=CASE WHEN bonus_day=date('now','localtime','-4 hours') THEN new_bonus+? ELSE ? END,
                bonus_day=date('now','localtime','-4 hours') WHERE id=1",
            params![count, count, count, count],
        )?;
        Ok(())
    }
    /// New-card quota: rated introductions today, additions still waiting,
    /// and the daily limit.
    pub fn new_quota(&self) -> Result<(u32, u32, u32)> {
        let (limit, done) = self.new_progress()?;
        let pending: u32 = self.db.query_row(
            "SELECT count(*) FROM study_cards WHERE reviews=0 AND due>=unixepoch('now','localtime','-4 hours','start of day','+4 hours','utc') AND priority>=0 AND ru<>''",
            [],
            |r| r.get(0),
        )?;
        Ok((done, pending, limit))
    }
    /// Lapses as Anki counts them: Again on a review card. Same review types
    /// as Card information (legacy types inferred from history).
    pub fn lapses(&self, id: &str, reverse: bool) -> Result<i64> {
        Ok(crate::statistics::lapses_by_key(&self.db)?
            .get(&format!("{id}:{}", u8::from(reverse)))
            .copied()
            .unwrap_or(0))
    }
    /// Anki's leech rule: the 8th lapse, then every 4 more (8, 12, 16…).
    pub fn is_new_leech(lapses: i64) -> bool {
        lapses >= LEECH_LAPSES && (lapses - LEECH_LAPSES) % (LEECH_LAPSES / 2) == 0
    }
    /// Active cards with at least LEECH_LAPSES lapses in either direction:
    /// id, word, meaning, lapses, paused.
    pub fn leeches(&self) -> Result<Vec<Leech>> {
        let lapses = crate::statistics::lapses_by_key(&self.db)?;
        let mut cards: HashMap<String, (String, String, bool)> = self
            .db
            .prepare("SELECT id,word,meaning,priority<0 FROM cards")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut out: Vec<Leech> = lapses
            .into_iter()
            .filter(|(_, n)| *n >= LEECH_LAPSES)
            .filter_map(|(key, n)| {
                let id = key.rsplit_once(':')?.0.to_owned();
                let (word, meaning, paused) = cards.get(&id)?.clone();
                Some((id, word, meaning, n, paused))
            })
            .collect();
        out.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(&b.1)));
        cards.clear();
        Ok(out)
    }
    /// The star in a word card: add the sense to study, or take it out again.
    /// Taking out pauses the card (priority -1) so review history stays and
    /// the change syncs; starring a paused card resumes it. Returns whether
    /// the sense is now in study.
    pub fn toggle_study(&self, word: &str, meaning: &str) -> Result<bool> {
        let card: Option<(String, i8)> = self
            .db
            .query_row(
                "SELECT id,priority FROM cards WHERE word=? AND meaning=?",
                params![normalize(word), normalize(meaning)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match card {
            Some((id, priority)) if priority >= 0 => {
                self.set_priority(&id, -1)?;
                Ok(false)
            }
            Some((id, _)) => {
                self.set_priority(&id, 0)?;
                Ok(true)
            }
            None => {
                self.add_dictionary_word(word, meaning)?;
                Ok(true)
            }
        }
    }
    /// A setting of this device (local_settings).
    pub fn local_setting(&self, key: &str) -> Option<String> {
        self.db.query_row("SELECT value FROM local_settings WHERE key=?", [key], |r| r.get(0)).ok()
    }
    pub fn set_local_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO local_settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
    /// Answers today (both directions) and the streak: consecutive study days,
    /// ending today or yesterday, with at least one answer.
    pub fn answers_and_streak(&self) -> Result<(u32, u32)> {
        let since = Utc::now().timestamp() - 400 * 86_400;
        let days: HashSet<chrono::NaiveDate> = self
            .db
            .prepare("SELECT reviewed FROM word_history WHERE reviewed>=?")?
            .query_map([since], |r| r.get::<_, i64>(0))?
            .flatten()
            .filter_map(|t| chrono::DateTime::from_timestamp(t, 0).map(study_day))
            .collect();
        let today_start = day_start(Utc::now());
        let today: u32 = self.db.query_row(
            "SELECT count(*) FROM word_history WHERE reviewed>=?",
            [today_start],
            |r| r.get(0),
        )?;
        let mut day = study_day(Utc::now());
        if !days.contains(&day) {
            day -= chrono::Duration::days(1);
        }
        let mut streak = 0;
        while days.contains(&day) {
            streak += 1;
            day -= chrono::Duration::days(1);
        }
        Ok((today, streak))
    }
    /// Good or Easy after thinking much longer than usual becomes one grade
    /// lower, so a word the learner hesitates on comes back sooner. "Usual" is
    /// the median thinking time of the last 200 Good/Easy answers (6 s until
    /// there are 20); the limit is 2.5 × that, at least 12 s. Answers with a
    /// pause away from the app or a long idle stretch are left alone.
    pub(crate) fn hesitation(&self, timing: &crate::timing::Timing, rating: Rating) -> Result<Option<Rating>> {
        if !matches!(rating, Rating::Good | Rating::Easy) || timing.focus_lost || timing.idle_capped {
            return Ok(None);
        }
        let mut recent: Vec<i64> = self
            .db
            .prepare(
                "SELECT json_extract(log,'$.timing.think_ms') FROM word_history
                 WHERE rating IN ('Good','Легко','Easy') AND json_extract(log,'$.timing.think_ms') IS NOT NULL
                   AND coalesce(json_extract(log,'$.timing.hesitant'),0)=0
                 ORDER BY reviewed DESC LIMIT 200",
            )?
            .query_map([], |r| r.get(0))?
            .flatten()
            .collect();
        recent.sort_unstable();
        let usual = if recent.len() >= 20 { recent[recent.len() / 2] } else { 6_000 };
        let limit = (usual as f64 * 2.5).max(12_000.) as u64;
        Ok((timing.think_ms > limit).then_some(match rating {
            Rating::Easy => Rating::Good,
            _ => Rating::Hard,
        }))
    }
    /// Other English words with the same Russian meaning (shout and yell are
    /// both «кричать»), most frequent first: a hint on a Russian-to-English card.
    pub fn synonyms(&self, word: &str, meaning: &str) -> Vec<String> {
        let variants: Vec<String> = meaning.split([',', ';']).map(normalize).filter(|v| !v.is_empty()).collect();
        let mut found: Vec<(i64, String)> = Vec::new();
        for v in &variants {
            if let Ok(mut stmt) = self.examples_db.prepare_cached(
                "SELECT word, min(rank) FROM ru_variants WHERE text=?1 AND word<>?2 COLLATE NOCASE GROUP BY word",
            ) && let Ok(rows) = stmt.query_map(params![v, word], |r| Ok((r.get::<_, i64>(1)?, r.get::<_, String>(0)?)))
            {
                found.extend(rows.flatten());
            }
        }
        found.sort();
        let mut out: Vec<String> = Vec::new();
        let target = normalize(word);
        for (_, w) in found {
            // A form of the word itself (lost for lose) is not a synonym.
            let form_of_target = self.lexicon.lookup(&w).iter().any(|(base, _, _)| *base == target);
            if !out.contains(&w) && normalize(&w) != target && !form_of_target {
                out.push(w);
            }
        }
        out.truncate(4);
        out
    }
    /// Put a sense at the front of the new-card queue, adding it first if needed.
    pub fn study_first(&self, word: &str, meaning: &str) -> Result<String> {
        let existing: Option<String> = self
            .db
            .query_row("SELECT id FROM cards WHERE word=? AND meaning=?", params![normalize(word), normalize(meaning)], |r| r.get(0))
            .optional()?;
        let id = match existing {
            Some(id) => id,
            None => self.add_dictionary_word(word, meaning)?.0,
        };
        self.set_priority(&id, 1)?;
        Ok(id)
    }
    pub fn set_priority(&self, id: &str, priority: i8) -> Result<()> {
        self.db.execute(
            "UPDATE cards SET priority=? WHERE id=?",
            params![priority, id],
        )?;
        Ok(())
    }
    /// One FSRSItem per studied card and direction, in chronological order.
    /// Grammar drills are excluded: their rounds follow different dynamics.
    pub(crate) fn training_items(db: &Connection) -> Result<Vec<fsrs::FSRSItem>> {
        let rows: Vec<(String, i64, String, i64)> = db
            .prepare(
                "SELECT card,reverse,CASE WHEN coalesce(json_extract(log,'$.scheduler_version'),0)<2 AND json_extract(log,'$.hint_used')=1 AND rating NOT IN ('Again','Ещё раз') THEN 'Hard' ELSE rating END,reviewed FROM word_history ORDER BY card,reverse,reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),seq",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut items = vec![];
        let mut group: Vec<(String, i64, String, i64)> = vec![];
        let flush = |group: &mut Vec<(String, i64, String, i64)>,
                     items: &mut Vec<fsrs::FSRSItem>|
         -> Result<()> {
            if group.is_empty() {
                return Ok(());
            }
            let mut prev = group[0].3;
            let mut first = true;
            let mut reviews = vec![];
            for (_, _, label, reviewed) in group.drain(..) {
                let delta = if first {
                    0.0
                } else {
                    (study_day(chrono::DateTime::from_timestamp(reviewed, 0).unwrap())
                        - study_day(chrono::DateTime::from_timestamp(prev, 0).unwrap()))
                    .num_days()
                    .max(0) as f32
                };
                first = false;
                prev = reviewed;
                reviews.push(fsrs::FSRSReview {
                    rating: rating_label(&label)?.number(),
                    delta_t: delta,
                });
                if reviews.len() > 1 {
                    items.push(fsrs::FSRSItem {
                        reviews: reviews.clone(),
                    });
                }
            }
            Ok(())
        };
        for row in rows {
            if !group.is_empty() && (group[0].0 != row.0 || group[0].1 != row.1) {
                flush(&mut group, &mut items)?;
            }
            group.push(row);
        }
        flush(&mut group, &mut items)?;
        Ok(items)
    }
    /// Refit the model once enough fresh history accumulated. Like Anki,
    /// new weights are kept only if they predict the history better (lower
    /// log loss) than the current ones; memory states are then recomputed.
    /// Returns true when new weights were stored.
    pub fn maybe_optimize(db: &Connection) -> Result<bool> {
        const MIN_ITEMS: usize = 200;
        const MIN_NEW_REVIEWS: i64 = 100;
        const MIN_INTERVAL_SECS: i64 = 7 * 86400;
        if !personalized(db) {
            return Ok(false);
        }
        let items = Self::training_items(db)?;
        if items.len() < MIN_ITEMS {
            return Ok(false);
        }
        let total = items.len() as i64;
        // The last attempt counts even when it kept the old weights.
        let (last_at, last_total): (i64, i64) = db.query_row(
            "SELECT max(coalesce((SELECT updated_at FROM fsrs_weights WHERE id=1),0),attempted_at),
                    max(coalesce((SELECT reviews FROM fsrs_weights WHERE id=1),0),attempted_items)
             FROM fsrs_options WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let now = Utc::now().timestamp();
        if total - last_total < MIN_NEW_REVIEWS || now - last_at < MIN_INTERVAL_SECS {
            return Ok(false);
        }
        let params = fsrs::compute_parameters(fsrs::ComputeParametersInput {
            train_set: items.clone(),
            model_version: fsrs::ComputeParametersVersion::Fsrs6,
            enable_short_term: true,
            ..Default::default()
        })?;
        let current = scheduler(&load_weights(db)).evaluate(items.clone(), |_| true)?;
        let candidate = scheduler(&params).evaluate(items, |_| true)?;
        let better = candidate.log_loss < current.log_loss;
        let result = format!(
            "{}: log loss {:.4} to {:.4}",
            if better {
                "updated"
            } else {
                "kept current weights"
            },
            current.log_loss,
            candidate.log_loss
        );
        db.execute(
            "UPDATE fsrs_options SET attempted_at=?,attempted_items=?,result=? WHERE id=1",
            params![now, total, result],
        )?;
        if !better {
            return Ok(false);
        }
        db.execute(
            "INSERT INTO fsrs_weights(id,params,updated_at,reviews) VALUES(1,?,?,?) ON CONFLICT(id) DO UPDATE SET params=excluded.params,updated_at=excluded.updated_at,reviews=excluded.reviews",
            params![serde_json::to_string(&params)?, now, total],
        )?;
        recompute_memory(db)?;
        Ok(true)
    }
    /// Settings summary: personal weights on/off, review count they were
    /// trained on, and the last optimizer result.
    pub fn fsrs_status(&self) -> Result<(bool, Option<i64>, String)> {
        let trained: Option<i64> = self
            .db
            .query_row("SELECT reviews FROM fsrs_weights WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()?;
        let (on, result): (bool, String) = self.db.query_row(
            "SELECT personalize,result FROM fsrs_options WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((
            on,
            trained.filter(|_| !load_weights(&self.db).is_empty()),
            result,
        ))
    }
    pub fn set_personalized(&self, on: bool) -> Result<()> {
        self.db
            .execute("UPDATE fsrs_options SET personalize=? WHERE id=1", [on])?;
        recompute_memory(&self.db)
    }
    pub fn record_view(&self, id: &str, reverse: bool) -> Result<i64> {
        if reverse {
            return Ok(self.db.query_row("INSERT INTO reverse_study(card,views) VALUES(?,1) ON CONFLICT(card) DO UPDATE SET views=views+1 RETURNING views", [id], |r| r.get(0))?);
        }
        Ok(self.db.query_row("INSERT INTO study_views(card,total) VALUES(?,1) ON CONFLICT(card) DO UPDATE SET total=total+1 RETURNING total",[id],|r|r.get(0))?)
    }
    #[cfg(test)]
    pub fn grade(&self, e: &Entry, rating: Rating, hinted: bool) -> Result<()> {
        self.grade_timed(e, rating, hinted, None)
    }
    /// Grade a card; `timing` is the attentive answer time (timing.rs), kept in
    /// the review log. duration_ms stays the Anki-style answer time (≤ 60 s).
    pub fn grade_timed(
        &self,
        e: &Entry,
        rating: Rating,
        hinted: bool,
        timing: Option<&crate::timing::Timing>,
    ) -> Result<()> {
        migrate_schedules(&self.db)?;
        let weights = load_weights(&self.db);
        let tx = self.db.unchecked_transaction()?;
        let (reverse, reviews, _other_reviews, priority): (bool, i64, i64, i8) = tx.query_row(
            "SELECT reverse,reviews,other_reviews,priority FROM study_cards WHERE id=?",
            [&e.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        ensure!(
            reverse == e.reverse && reviews == e.reviews && priority >= 0,
            "Card or direction changed"
        );
        // Limits gate admission to the queue (learning::queue), not answers:
        // a card already on screen can always be graded, as in Anki, even if
        // a sync meanwhile used up today's limits.
        let history = if reverse {
            "reverse_reviews"
        } else {
            "reviews"
        };
        let old_row: Option<(Option<String>, i64, i64)> = if reverse {
            tx.query_row(
                "SELECT schedule,due,reviews FROM reverse_study WHERE card=?",
                [&e.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        } else {
            let row: (String, i64, i64) = tx.query_row(
                "SELECT schedule,due,reviews FROM cards WHERE id=?",
                [&e.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            Some((Some(row.0), row.1, row.2))
        };
        let json: Option<String> = if reverse {
            tx.execute(
                "INSERT OR IGNORE INTO reverse_study(card) VALUES(?)",
                [&e.id],
            )?;
            tx.query_row(
                "SELECT schedule FROM reverse_study WHERE card=?",
                [&e.id],
                |r| r.get(0),
            )?
        } else {
            Some(
                tx.query_row("SELECT schedule FROM cards WHERE id=?", [&e.id], |r| {
                    r.get(0)
                })?,
            )
        };
        let now = Utc::now();
        let fsrs = scheduler(&weights);
        let retention = 0.9;
        let state = match json.as_deref().map(serde_json::from_str::<Memory>) {
            None => None,
            Some(Ok(memory)) => Some(memory),
            // Schedules stored by older app versions are replayed once with
            // the current model; the row is rewritten below.
            Some(Err(_)) => {
                let rows: Vec<(String, i64, bool)> = tx
                    .prepare(&format!(
                        "SELECT rating,reviewed,CASE WHEN coalesce(json_extract(log,'$.scheduler_version'),0)<2 THEN coalesce(json_extract(log,'$.hint_used'),0) ELSE 0 END FROM {table} WHERE card=? ORDER BY reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),id",
                        table = history
                    ))?
                    .query_map([&e.id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let mut timeline = vec![];
                for (label, time, hinted) in rows {
                    timeline.push((time, rating_label(&label)?, hinted));
                }
                Some(rebuild_memory(&fsrs, retention, &timeline, &e.id).0)
            }
        };
        let seed = format!("{}:{}:{rating:?}", e.id, now.timestamp());
        let (memory, due, mut log) =
            schedule_review(&fsrs, state, now, rating, hinted, retention, &seed)?;
        if let Some(t) = timing {
            log["duration_ms"] = t.active_ms.min(60_000).into();
            log["timing"] = t.to_json();
        }
        let previous_ms: i64 = tx.query_row(&format!("SELECT coalesce(max(coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000)),0) FROM {history} WHERE card=?"), [&e.id], |r| r.get(0))?;
        log["reviewed_ms"] = now.timestamp_millis().max(previous_ms + 1).into();
        ensure!(
            tx.execute(
                if reverse { "UPDATE reverse_study SET schedule=?,due=?,reviews=reviews+1 WHERE card=? AND reviews=?" } else { "UPDATE cards SET schedule=?,due=?,reviews=reviews+1 WHERE id=? AND reviews=? AND priority>=0" },
                params![serde_json::to_string(&memory)?, due, e.id, e.reviews]
            )? == 1,
            "Card already reviewed or paused"
        );
        let event: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
        tx.execute(
            &format!("INSERT INTO {history} VALUES(?,?,?,?,?,?)"),
            params![
                event,
                e.id,
                rating.label(),
                now.timestamp(),
                due,
                serde_json::to_string(&log)?
            ],
        )?;
        let reverse_existed = old_row.is_some();
        let (old_schedule, old_due, old_reviews) = old_row.unwrap_or((None, 0, 0));
        tx.execute("INSERT INTO last_grade_undo VALUES(1,?,?,?,?,?,?,?,?)
            ON CONFLICT(id) DO UPDATE SET card=excluded.card,reverse=excluded.reverse,event=excluded.event,
            old_schedule=excluded.old_schedule,old_due=excluded.old_due,old_reviews=excluded.old_reviews,
            reverse_existed=excluded.reverse_existed,created=excluded.created",
            params![e.id, reverse, event, old_schedule, old_due, old_reviews,
                i64::from(reverse_existed), now.timestamp()])?;
        tx.commit()?;
        Ok(())
    }

    /// Whether the latest Study answer can still be undone (ten minutes,
    /// and only until the next sync).
    pub fn can_undo_grade(&self) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM last_grade_undo WHERE id=1 AND created>=?)",
            [Utc::now().timestamp()-600], |r| r.get(0))?)
    }

    /// Undo the most recent word grade. Returns an error if its event or card
    /// state changed (including by sync) rather than risking deleting newer data.
    pub fn undo_last_grade(&self) -> Result<(String, bool)> {
        let tx = self.db.unchecked_transaction()?;
        let row: Option<UndoRow> = tx.query_row(
            "SELECT card,reverse,event,old_schedule,old_due,old_reviews,reverse_existed,created FROM last_grade_undo WHERE id=1",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get::<_,i64>(6)?!=0,r.get(7)?))).optional()?;
        let (card, reverse, event, schedule, due, reviews, existed, created) =
            row.context("No recent grade to undo")?;
        ensure!(
            Utc::now().timestamp() - created <= 600,
            "Undo period has expired"
        );
        let (table, key) = if reverse {
            ("reverse_study", "card")
        } else {
            ("cards", "id")
        };
        let history = if reverse {
            "reverse_reviews"
        } else {
            "reviews"
        };
        let current: (i64, i64) = tx.query_row(
            &format!("SELECT reviews,due FROM {table} WHERE {key}=?"),
            [&card],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            current.0 == reviews + 1,
            "Card has changed; grade cannot be undone"
        );
        let count: i64 = tx.query_row(
            &format!("SELECT count(*) FROM {history} WHERE id=? AND card=? AND due=?"),
            params![event, card, current.1],
            |r| r.get(0),
        )?;
        ensure!(count == 1, "Grade event has changed; cannot undo");
        tx.execute(
            &format!("DELETE FROM {history} WHERE id=? AND card=?"),
            params![event, card],
        )?;
        if reverse && !existed {
            tx.execute(
                "DELETE FROM reverse_study WHERE card=? AND reviews=1",
                [&card],
            )?;
        } else {
            tx.execute(
                &format!("UPDATE {table} SET schedule=?,due=?,reviews=? WHERE {key}=?"),
                params![schedule, due, reviews, card],
            )?;
        }
        tx.execute("DELETE FROM last_grade_undo WHERE id=1", [])?;
        tx.commit()?;
        Ok((card, reverse))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn last_grade_undo_restores_forward_and_reverse_state() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-undo-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "undoable".into(),
            meaning: "отменяемый".into(),
            en: "A test.".into(),
            ru: "Тест.".into(),
            ..Default::default()
        })?;
        let card = lib
            .rows()?
            .into_iter()
            .find(|e| e.word == "undoable")
            .unwrap();
        let before: (String, i64, i64) = lib.db.query_row(
            "SELECT schedule,due,reviews FROM cards WHERE id=?",
            [&card.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        lib.grade(&card, Rating::Good, false)?;
        assert!(lib.can_undo_grade()?);
        lib.undo_last_grade()?;
        let after: (String, i64, i64) = lib.db.query_row(
            "SELECT schedule,due,reviews FROM cards WHERE id=?",
            [&card.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(after, before);
        let n: i64 = lib.db.query_row(
            "SELECT count(*) FROM reviews WHERE card=?",
            [&card.id],
            |r| r.get(0),
        )?;
        assert_eq!(n, 0);
        lib.db
            .execute("UPDATE presentation_settings SET reverse=1", [])?;
        let reverse_card = lib.rows()?.into_iter().find(|e| e.id == card.id).unwrap();
        lib.grade(&reverse_card, Rating::Again, true)?;
        lib.undo_last_grade()?;
        let n: i64 = lib.db.query_row(
            "SELECT count(*) FROM reverse_study WHERE card=?",
            [&card.id],
            |r| r.get(0),
        )?;
        assert_eq!(
            n, 0,
            "undo removes a direction row created only by the reverted grade"
        );
        assert!(!lib.can_undo_grade()?);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn manual_word_uses_a_matching_example_without_overwriting_user_text() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-manual-example-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let (id, _) = lib.add_manual_word("means", "способ", "noun", "", "")?;
        let first = lib.rows()?.into_iter().find(|e| e.id == id).unwrap();
        assert_eq!(first.en, "Email is a convenient means of communication.");
        let (other, _) = lib.add_manual_word("adult", "взрослый", "adjective", "", "")?;
        let adjective = lib.rows()?.into_iter().find(|e| e.id == other).unwrap();
        assert_eq!(
            adjective.en,
            "The clinic has a separate entrance for adult patients."
        );
        let (custom, _) =
            lib.add_manual_word("way", "способ", "noun", "My own way.", "Мой способ.")?;
        let (same, added) = lib.add_manual_word("way", "способ", "noun", "", "")?;
        assert!(!added);
        assert_eq!(same, custom);
        assert_eq!(
            lib.rows()?.into_iter().find(|e| e.id == custom).unwrap().en,
            "My own way."
        );
        let (unknown, _) =
            lib.add_manual_word("means", "неизвестное тестовое значение", "noun", "", "")?;
        let pending = lib.rows()?.into_iter().find(|e| e.id == unknown).unwrap();
        assert_eq!(
            (pending.en.as_str(), pending.ru.as_str()),
            ("means", "неизвестное тестовое значение")
        );
        assert!(
            lib.curated("think", "думать")?
                .any(|(en, _)| en == "I think this route is faster by bus.")
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn refresh_does_not_replace_existing_sentence_with_bare_word() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-keep-sentence-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "means".into(),
            meaning: "неизвестное значение".into(),
            en: "An exceptionally uncommon means exists.".into(),
            ru: "Существует необычный способ.".into(),
            credit: "VocabularyTrainer · authored example".into(),
            ..Default::default()
        })?;
        let before = lib.rows()?.into_iter().find(|e| e.word == "means").unwrap();
        lib.refresh_dictionary()?;
        let after = lib.rows()?.into_iter().find(|e| e.word == "means").unwrap();
        assert_eq!((&after.en, &after.ru), (&before.en, &before.ru));
        assert_eq!(
            (&after.id, after.due, after.reviews),
            (&before.id, before.due, before.reviews)
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn saved_word_only_cards_find_examples_for_their_exact_meanings() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("vt-word-pairs-repair-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let cases = [
            ("baby", "ребенок"),
            ("actually", "действительно"),
            ("use", "прок"),
            ("while", "время"),
            ("point", "пункт"),
            ("afraid", "бояться"),
            ("quite", "вполне"),
            ("hurt", "ранить"),
            ("fight", "бороться"),
            ("rest", "отдохнуть"),
            ("cut", "порез"),
            ("trouble", "беда"),
            ("front", "перед"),
            ("along", "вместе"),
        ];
        for (word, meaning) in cases {
            lib.save(&Entry {
                word: word.into(),
                meaning: meaning.into(),
                en: word.into(),
                ru: meaning.into(),
                ..Default::default()
            })?;
        }
        let before: std::collections::HashMap<_, _> = lib
            .rows()?
            .into_iter()
            .map(|e| (e.word, (e.id, e.due, e.reviews)))
            .collect();
        lib.refresh_dictionary()?;
        let after = lib.rows()?;
        for e in &after {
            assert_ne!(e.en, e.word, "{}", e.word);
            assert_ne!(e.ru, e.meaning, "{}", e.word);
            assert_eq!(
                (&e.id, e.due, e.reviews),
                (&before[&e.word].0, before[&e.word].1, before[&e.word].2)
            );
        }
        assert_eq!(after.len(), cases.len());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn means_way_card_recovers_example_without_losing_history() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-means-example-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "means".into(),
            meaning: "способ".into(),
            en: "means".into(),
            ru: "способ".into(),
            ..Default::default()
        })?;
        let before = lib.rows()?.into_iter().find(|e| e.word == "means").unwrap();
        let id = before.id.clone();
        lib.refresh_dictionary()?;
        let after = lib.rows()?.into_iter().find(|e| e.id == id).unwrap();
        assert_eq!(after.en, "Email is a convenient means of communication.");
        assert_eq!(after.ru, "Электронная почта — удобный способ общения.");
        assert_eq!(
            (after.id, after.due, after.reviews),
            (before.id, before.due, before.reviews)
        );
        let alts = lib.example_alts("means", "способ", "", &after.en, Some("noun"))?;
        assert!(alts.iter().any(|(en, _, _)| en.contains("bus")));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn sqlite_examples_cover_tsv_and_use_index() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-sqlite-examples-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let count: i64 =
            lib.examples_db
                .query_row("SELECT count(*) FROM examples WHERE source=0", [], |r| {
                    r.get(0)
                })?;
        assert_eq!(
            count as usize,
            include_str!("../tests/fixtures/authored-examples.tsv")
                .lines()
                .count()
        );
        let plan: String = lib.examples_db.query_row(
            "EXPLAIN QUERY PLAN SELECT word FROM examples WHERE word=? COLLATE NOCASE AND source=0",
            ["know"],
            |r| r.get(3),
        )?;
        assert!(plan.contains("examples_word"), "{plan}");
        assert!(lib.examples_db.execute("DELETE FROM examples", []).is_err());
        assert_eq!(
            lib.authored_rows("cctv")?[0].2,
            "The shop uses CCTV to deter theft."
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn ten_thousand_database_expands_without_changing_review_history() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let old = include_str!("schema.sql").replace("BETWEEN 1 AND 20000", "BETWEEN 1 AND 10000");
        db.execute_batch(&old)?;
        db.execute("INSERT INTO cards VALUES('test','work','работать',107,0,'I work here.','Я здесь работаю.','','{}',123,1)", [])?;
        db.execute(
            "INSERT INTO reviews VALUES('event','test','Good',100,123,'{}')",
            [],
        )?;
        db.execute(
            "INSERT INTO discovery_answers VALUES('work',0,1,107,100)",
            [],
        )?;
        migrate_word_goal(&db)?;
        let (rank, due, reviews): (i64, i64, i64) = db.query_row(
            "SELECT rank,due,reviews FROM cards WHERE id='test'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(
            rank,
            crate::coverage::frequency_position("work").unwrap() as i64
        );
        assert_eq!((due, reviews), (123, 1));
        assert_eq!(
            db.query_row("SELECT count(*) FROM reviews WHERE id='event'", [], |r| r
                .get::<_, i64>(
                0
            ))?,
            1
        );
        db.execute(
            "INSERT INTO discovery_answers VALUES('example',0,0,10451,1)",
            [],
        )?;
        Ok(())
    }
    #[test]
    fn older_frequency_database_migrates_without_losing_progress() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let old = include_str!("schema.sql")
            .replace(
                "1000,2000,3000,4000,5000,6000,7000,8000,9000,10000,11000,12000,13000,14000,15000,16000,17000,18000,19000,20000",
                "1000,2000,3000,4000,5000",
            )
            .replace("BETWEEN 1 AND 20000", "BETWEEN 1 AND 5000");
        db.execute_batch(&old)?;
        db.execute(
            "INSERT INTO discovery_answers VALUES('worked',0,1,656,123)",
            [],
        )?;
        migrate_word_goal(&db)?;
        let (rank, checked): (i64, i64) = db.query_row(
            "SELECT rank,checked_at FROM discovery_answers WHERE word='worked'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(
            rank,
            crate::coverage::frequency_position("work").unwrap() as i64
        );
        assert_eq!(checked, 123);
        db.execute(
            "INSERT INTO discovery_answers VALUES('example',0,0,10451,1)",
            [],
        )?;
        db.execute("UPDATE presentation_settings SET frequency_goal=10000", [])?;
        assert!(db.prepare("SELECT * FROM study_cards").is_ok());
        Ok(())
    }
    #[test]
    fn learn_ahead_setting_is_persisted_and_defaults_to_strict() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-learn-ahead-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let current: i64 = lib.db.query_row(
            "SELECT learn_ahead FROM study_settings WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(current, 0);
        lib.db
            .execute("UPDATE study_settings SET learn_ahead=300 WHERE id=1", [])?;
        drop(lib);
        let reopened = Library::open(&root)?;
        let stored: i64 = reopened.db.query_row(
            "SELECT learn_ahead FROM study_settings WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(stored, 300);
        drop(reopened);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn ambiguous_example_uses_selected_part() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-example-part-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let senses = lib.lexicon.lookup("cook");
        let (_, meaning, _) = senses.iter().find(|s| s.2 == "verb").unwrap();
        assert!(
            !lib.lexicon
                .matches_example_part("Tom is a bad cook.", "cook", meaning)
        );
        assert!(
            lib.lexicon
                .matches_example_part("Can you cook?", "cook", meaning)
        );
        let examples = lib.suggest("cook", meaning, "")?;
        assert!(!examples.is_empty());
        assert!(
            !examples
                .iter()
                .any(|(en, _, _, _)| en == "Tom is a bad cook.")
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn star_adds_a_sense_then_pauses_and_resumes_the_same_card() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-star-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let meaning = lib.lexicon.lookup("avoid")[0].1.clone();
        assert!(lib.toggle_study("avoid", &meaning)?);
        let state = || -> Result<(i64, i64)> {
            Ok(lib
                .db
                .query_row("SELECT count(*),min(priority) FROM cards", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?)
        };
        assert_eq!(state()?, (1, 0));
        assert!(!lib.toggle_study("avoid", &meaning)?);
        assert_eq!(state()?, (1, -1));
        assert!(lib.toggle_study("avoid", &meaning)?);
        assert_eq!(state()?, (1, 0));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn support_vocabulary_follows_grades_and_hints() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-support-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "try".into(),
            meaning: "пытаться".into(),
            ..Default::default()
        })?;
        let score = || -> Result<_> {
            let profile = WordKnowledge::load(&lib.db)?;
            Ok(lib.support_words("I tried to avoid him.", "avoid", &profile))
        };
        assert!(score()?.is_none());
        let meaning = lib.lexicon.lookup("avoid")[0].1.clone();
        let (id, _) = lib.add_dictionary_word("avoid", &meaning)?;
        let selected = lib.rows()?.into_iter().find(|e| e.id == id).unwrap();
        assert!(selected.en.contains("avoid") || selected.en.contains("Avoid"));
        assert_ne!(selected.en, "I try to avoid him.");
        let grade = |rating, hinted| -> Result<()> {
            let card = lib.rows()?.into_iter().find(|e| e.word == "try").unwrap();
            lib.grade(&card, rating, hinted)
        };
        grade(Rating::Good, true)?;
        assert!(score()?.is_none());
        grade(Rating::Good, false)?;
        assert!(score()?.unwrap() < (0, 100));
        grade(Rating::Again, false)?;
        assert!(score()?.is_none());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn long_hesitation_lowers_good_and_easy_only_when_attentive() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-hesitate-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let t = |think_ms: u64| crate::timing::Timing { think_ms, active_ms: think_ms, ..Default::default() };
        assert!(matches!(lib.hesitation(&t(20_000), Rating::Good)?, Some(Rating::Hard)));
        assert!(matches!(lib.hesitation(&t(20_000), Rating::Easy)?, Some(Rating::Good)));
        assert!(lib.hesitation(&t(5_000), Rating::Good)?.is_none());
        assert!(lib.hesitation(&t(20_000), Rating::Again)?.is_none());
        let away = crate::timing::Timing { focus_lost: true, ..t(40_000) };
        assert!(lib.hesitation(&away, Rating::Good)?.is_none());
        // Studying today starts a streak of one day.
        assert_eq!(lib.answers_and_streak()?, (0, 0));
        lib.toggle_study("know", "знать")?;
        let card = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
        lib.grade(&card, Rating::Good, false)?;
        assert_eq!(lib.answers_and_streak()?, (1, 1));
        lib.set_local_setting("daily_goal", "40")?;
        assert_eq!(lib.local_setting("daily_goal").as_deref(), Some("40"));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn a_card_walks_through_its_examples_and_tenses() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-tense-cycle-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let tenses = lib.tense_examples("know", "знать")?;
        assert!(tenses.len() >= 3, "tense examples for know");
        let anchors: Vec<_> = lib.curated_for_part("know", "знать", Some("verb"))?.collect();
        lib.toggle_study("know", "знать")?;
        let mut seen = vec![];
        let rounds = 6 * (anchors.len() + tenses.len());
        for _ in 0..rounds {
            let card = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
            seen.push(card.en.clone());
            assert!(lib.rotate_example(&card)?);
        }
        // Every authored and tense sentence comes up.
        assert!(tenses.iter().all(|t| seen.contains(&t.en)));
        assert!(anchors.iter().all(|(en, _)| seen.contains(en)));
        // Negatives and questions come up in about their share when the card has them.
        for kind in ["negative", "question"] {
            if tenses.iter().any(|t| t.kind == kind) {
                let share = seen.iter().filter(|en| sentence_kind(en) == kind).count() as f64 / rounds as f64;
                assert!((0.1..0.35).contains(&share), "{kind}: {share}");
            }
        }
        // A tense sentence survives reopening the library.
        let card = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
        lib.db.execute("UPDATE cards SET en=?,ru=?,credit=? WHERE id=?", params![tenses[0].en, tenses[0].ru, TENSE_CREDIT, card.id])?;
        drop(lib);
        let lib = Library::open(&root)?;
        let card = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
        assert_eq!(card.en, tenses[0].en);
        let note = lib.tense_note("know", &tenses[0].en).unwrap();
        assert!(!note.why.is_empty() && !tense_name(&note.tense).is_empty());
        // A sentence from a video is kept.
        let card = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
        lib.db.execute("UPDATE cards SET en='I know this street from the film.',ru='Я знаю эту улицу по фильму.' WHERE id=?", [&card.id])?;
        let card = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
        assert!(!lib.rotate_example(&card)?);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn simple_words_are_levels_a1_to_b1() {
        let levels = include_str!("../assets/frequency-levels.tsv");
        let simple = levels.lines().take_while(|l| l.ends_with("\ta1") || l.ends_with("\ta2") || l.ends_with("\tb1")).count();
        assert_eq!(simple, SIMPLE_WORDS);
    }
    #[test]
    fn simple_vocabulary_in_drills_and_word_cards() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-common-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let old = "Her old friends now avoid her";
        let knowledge = WordKnowledge::default();
        assert!(lib.support_words(old, "avoid", &knowledge).is_some());
        assert_eq!(
            lib.support_words("I try to avoid him.", "avoid", &knowledge),
            Some((0, 100))
        );
        lib.save(&Entry {
            word: "avoid".into(),
            meaning: "избегать".into(),
            en: old.into(),
            ru: "Ее старые друзья теперь избегают ее".into(),
            credit: DICTIONARY_CREDIT.into(),
            ..Default::default()
        })?;
        let before = lib.rows()?.remove(0);
        lib.refresh_dictionary()?;
        let after = lib.rows()?.remove(0);
        assert_eq!(after.en, old);
        assert_eq!(
            (before.id, before.due, before.reviews),
            (after.id, after.due, after.reviews)
        );
        let sentences = include_str!("../assets/grammar-drills.tsv")
            .lines()
            .map(|l| l.split('\t').nth(4).unwrap())
            .chain(
                include_str!("../assets/grammar-examples.tsv")
                    .lines()
                    .map(|l| l.split('\t').nth(1).unwrap()),
            )
            .chain(
                include_str!("../assets/grammar-core.tsv")
                    .lines()
                    .map(|l| l.split('\t').nth(4).unwrap()),
            )
            .chain(
                include_str!("../assets/grammar-usage.tsv")
                    .lines()
                    .map(|l| l.split('\t').nth(2).unwrap()),
            );
        // Drills train choosing a tense, so answers stay short.
        assert!(sentences.clone().all(|s| s.split_whitespace().count() <= 9));
        // Names (Anna, Paris) are not vocabulary: a capitalised word that is
        // unknown in lower case is skipped.
        let rare: std::collections::BTreeSet<_> = sentences
            .flat_map(|s| s.split(|c: char| !c.is_alphabetic()))
            .filter(|s| !s.is_empty())
            .filter(|s| {
                !(s.starts_with(char::is_uppercase)
                    && lib.frequency_rank(&s.to_lowercase()).is_none())
            })
            .filter(|s| lib.frequency_rank(s).unwrap_or(usize::MAX) > 2000)
            .collect();
        assert!(rare.is_empty(), "Outside the top 2,000: {rare:?}");
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn selected_grade_has_one_meaning_in_schedule_and_history() -> Result<()> {
        let fsrs = scheduler(&[]);
        let now = Utc::now();
        // A grade is not silently transformed by presentation metadata.
        for (pressed, hinted, reference) in [
            (Rating::Good, true, Rating::Good),
            (Rating::Easy, true, Rating::Easy),
            (Rating::Hard, true, Rating::Hard),
            (Rating::Again, true, Rating::Again),
        ] {
            let (m1, d1, _) = schedule_review(&fsrs, None, now, pressed, hinted, 0.9, "k")?;
            let (m2, d2, _) = schedule_review(&fsrs, None, now, reference, false, 0.9, "k")?;
            assert_eq!((m1, d1), (m2, d2), "{pressed:?} with hint");
        }
        // Metadata must not alter an Easy interval.
        let (_, hinted_due, _) = schedule_review(&fsrs, None, now, Rating::Easy, true, 0.9, "k")?;
        let (_, plain_due, _) = schedule_review(&fsrs, None, now, Rating::Easy, false, 0.9, "k")?;
        assert_eq!(hinted_due, plain_due);
        // The stored log still records the pressed rating and the hint.
        let root = std::env::temp_dir().join(format!("vt-hint-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "alone".into(),
            meaning: "test".into(),
            ..Default::default()
        })?;
        let card = lib.rows()?.remove(0);
        lib.grade(&card, Rating::Good, true)?;
        let (rating, hinted): (String, bool) = lib.db.query_row(
            "SELECT rating,coalesce(json_extract(log,'$.hint_used'),0) FROM reviews",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!((rating.as_str(), hinted), ("Good", true));
        assert!(lib.rows()?.remove(0).reviews == 1);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn fuzz_matches_anki_bounds_without_fuzzing_short_intervals() -> Result<()> {
        assert_eq!(fuzz_bounds(1.0, 1), (1, 1));
        assert_eq!(fuzz_bounds(2.0, 1), (2, 2));
        let days: HashSet<_> = (0..100)
            .map(|i| review_days(10.0, 1, Some(&i.to_string())))
            .collect();
        assert!(days.len() > 1);
        assert!(days.iter().all(|d| (8..=12).contains(d)));
        assert_eq!(review_days(1.0, 1, Some("anything")), 1);
        Ok(())
    }

    #[test]
    fn rating_preview_follows_learning_steps() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-preview-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "preview".into(),
            meaning: "test".into(),
            en: "en".into(),
            ru: "ru".into(),
            ..Default::default()
        })?;
        let card = lib.rows()?.remove(0);
        // Fresh card: short steps, Easy still far away.
        let (step, preview) = lib.rating_preview(&card, false)?;
        assert_eq!(step, 0);
        let seconds: Vec<i64> = preview.into_iter().map(|(_, secs)| secs).collect();
        assert_eq!(&seconds[..3], &[60, 330, 600]);
        assert_eq!(seconds[3], 8 * 86400); // Anki FSRS-6 default Easy, not fixed 4d
        lib.grade(&card, Rating::Good, false)?;
        let card = lib.rows()?.remove(0);
        let (step, preview) = lib.rating_preview(&card, false)?;
        assert_eq!(step, 1);
        let seconds: Vec<i64> = preview.into_iter().map(|(_, secs)| secs).collect();
        assert_eq!(&seconds[..2], &[60, 600]);
        assert!(seconds[2] >= 86400);
        assert!(seconds[3] > seconds[2]);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn old_authored_sentences_move_to_the_dictionary_and_chosen_ones_stay() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-authored-migrate-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "means".into(),
            meaning: "способ".into(),
            en: "An old, loosely translated sentence.".into(),
            ru: "Старая вольная фраза.".into(),
            credit: AUTHORED_CREDIT.into(),
            ..Default::default()
        })?;
        let before = lib.rows()?.remove(0);
        lib.refresh_dictionary()?;
        let after = lib.rows()?.remove(0);
        assert_eq!(after.en, "Email is a convenient means of communication.");
        assert_eq!(
            (&after.id, after.due, after.reviews),
            (&before.id, before.due, before.reviews)
        );
        // A dictionary sentence chosen with the arrows survives later refreshes.
        let alt = lib
            .example_alts("means", "способ", "", &after.en, Some("noun"))?
            .remove(0);
        lib.db.execute(
            "UPDATE cards SET en=?,ru=? WHERE id=?",
            params![alt.0, alt.1, after.id],
        )?;
        lib.refresh_dictionary()?;
        assert_eq!(lib.rows()?.remove(0).en, alt.0);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn new_quota_counts_rated_and_pending() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-quota-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for word in ["first", "second"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
        }
        assert_eq!(lib.new_quota()?, (0, 2, 15));
        let card = lib.rows()?.into_iter().find(|e| e.word == "first").unwrap();
        lib.grade(&card, Rating::Good, false)?;
        assert_eq!(lib.new_quota()?, (1, 1, 15));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn leeches_count_only_lapses_of_learned_cards() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-leeches-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.db.execute(
            "UPDATE study_settings SET daily_limit=9999,new_limit=9999",
            [],
        )?;
        for word in ["struggle", "lapse"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
        }
        let grade = |word: &str, rating: Rating| -> Result<()> {
            let card = lib.rows()?.into_iter().find(|e| e.word == word).unwrap();
            lib.grade(&card, rating, false)
        };
        // Failing a card that was never learned is not a lapse.
        for _ in 0..10 {
            grade("struggle", Rating::Again)?;
        }
        grade("lapse", Rating::Easy)?;
        for n in 1..=LEECH_LAPSES {
            grade("lapse", Rating::Again)?;
            grade("lapse", Rating::Again)?; // a failed relearning step is not another lapse
            grade("lapse", Rating::Good)?;
            let id = lib
                .rows()?
                .into_iter()
                .find(|e| e.word == "lapse")
                .unwrap()
                .id;
            assert_eq!(lib.lapses(&id, false)?, n);
        }
        let leeches = lib.leeches()?;
        assert_eq!(leeches.len(), 1);
        assert_eq!(
            (leeches[0].1.as_str(), leeches[0].3),
            ("lapse", LEECH_LAPSES)
        );
        assert!(
            Library::is_new_leech(8)
                && Library::is_new_leech(12)
                && !Library::is_new_leech(9)
                && !Library::is_new_leech(4)
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn interval_text_formats() {
        use crate::design::interval_text;
        assert_eq!(interval_text(0), "now");
        assert_eq!(interval_text(59), "now");
        assert_eq!(interval_text(300), "5m");
        assert_eq!(interval_text(89 * 60), "89m");
        assert_eq!(interval_text(90 * 60), "1h");
        assert_eq!(interval_text(47 * 3600), "1d");
        assert_eq!(interval_text(330), "5:30");
        assert_eq!(interval_text(48 * 3600), "2d");
        assert_eq!(interval_text(13 * 86400), "13d");
        assert_eq!(interval_text(21 * 86400), "21d");
        // Hard/Good/Easy around two weeks must stay distinguishable.
        assert_eq!(
            [15, 18, 20].map(|d| interval_text(d * 86400)),
            ["15d", "18d", "20d"]
        );
        assert_eq!(interval_text(42 * 86400), "1.4mo");
        assert_eq!(interval_text(60 * 86400), "2mo");
        assert_eq!(interval_text(400 * 86400), "1.1y");
    }
    #[test]
    fn rows_carry_learning_steps_for_counts() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-steps-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for word in ["new-one", "new-two", "learned"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
        }
        let counts = |lib: &Library| -> Result<(usize, usize, usize)> {
            let now = Utc::now().timestamp();
            let (mut fresh, mut learning, mut review) = (0, 0, 0);
            for e in lib.rows()? {
                if e.priority < 0 || e.ru.is_empty() {
                    continue;
                }
                if e.reviews == 0 && e.step == 0 {
                    fresh += 1;
                } else if e.step < 2 {
                    learning += 1;
                } else if e.due <= now {
                    review += 1;
                }
            }
            Ok((fresh, learning, review))
        };
        assert_eq!(counts(&lib)?, (3, 0, 0));
        let card = lib
            .rows()?
            .into_iter()
            .find(|e| e.word == "learned")
            .unwrap();
        lib.grade(&card, Rating::Good, false)?;
        assert_eq!(
            lib.rows()?
                .iter()
                .find(|e| e.word == "learned")
                .unwrap()
                .step,
            1
        );
        assert_eq!(counts(&lib)?, (2, 1, 0));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn example_alts_exclude_the_current_sentence() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-alts-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "avoid".into(),
            meaning: "избегать".into(),
            en: "en".into(),
            ru: "ru".into(),
            ..Default::default()
        })?;
        let card = lib.rows()?.remove(0);
        let alts = lib.example_alts(
            &card.word,
            &card.meaning,
            &card.context,
            &card.en,
            Some(&card.pos),
        )?;
        assert!(!alts.is_empty());
        assert!(alts.iter().all(|(en, _, _)| en != &card.en));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn optimizer_stays_dormant_without_history() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-optim-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "dormant".into(),
            meaning: "test".into(),
            en: "en".into(),
            ru: "ru".into(),
            ..Default::default()
        })?;
        let card = lib.rows()?.remove(0);
        lib.grade(&card, Rating::Good, false)?;
        // A single review is far below the training threshold.
        assert!(!Library::maybe_optimize(&lib.db)?);
        assert!(load_weights(&lib.db).is_empty());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn limits_admit_new_cards_but_answer_count_includes_failures() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-limits-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.db
            .execute("UPDATE study_settings SET daily_limit=2,new_limit=1", [])?;
        for word in ["first", "second"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                ..Default::default()
            })?;
        }
        let rows = lib.rows()?;
        lib.record_view(&rows[0].id, false)?;
        assert_eq!(lib.daily_progress()?, (2, 0));
        lib.grade(&rows[0], Rating::Again, false)?;
        // Limits gate the queue; an answer to a card on screen is never refused.
        let admitted = |lib: &Library| -> Result<bool> {
            let (limit, used) = lib.review_budget()?;
            let (new_limit, new_used) = lib.new_progress()?;
            let rows = lib.rows()?;
            Ok(crate::learning::queue(
                &rows,
                Utc::now().timestamp(),
                limit.saturating_sub(used) as usize,
                new_limit.saturating_sub(new_used) as usize,
            )
            .iter()
            .any(|e| e.word == "second"))
        };
        assert!(!admitted(&lib)?);
        let first = lib
            .rows()?
            .into_iter()
            .find(|r| r.id == rows[0].id)
            .unwrap();
        lib.grade(&first, Rating::Easy, false)?;
        drop(lib);
        let lib = Library::open(&root)?;
        assert_eq!(lib.new_progress()?, (1, 1));
        assert_eq!(lib.daily_progress()?, (2, 2));
        assert_eq!(lib.review_budget()?, (2, 1));
        assert!(!admitted(&lib)?);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn enrich_existing_sense_without_replacing_reviewed_prompt() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-dictionary-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "blame".into(),
            meaning: "вина".into(),
            en: "My own sentence.".into(),
            ru: "Моя фраза.".into(),
            ..Default::default()
        })?;
        lib.grade(&lib.rows()?[0], Rating::Easy, false)?;
        let before = lib.rows()?.remove(0);
        lib.refresh_dictionary()?;
        drop(lib);
        let lib = Library::open(&root)?;
        let card = lib.rows()?.remove(0);
        assert_eq!(
            (card.en, card.ru, card.reviews, card.due),
            (before.en, before.ru, before.reviews, before.due)
        );
        // Dictionary senses carry no Tatoeba/WordNet example any more.
        assert_eq!(card.dictionary_example, None);
        assert_eq!(card.pos, "noun");
        assert_eq!(card.pronunciation, "/bleɪm/");
        assert_eq!(
            lib.lexicon
                .sense("record", "записывать, записать")
                .unwrap()
                .ipa,
            "/ɹɨˈkɔːd/"
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn context_review_and_reopen() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-test-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let examples = lib.suggest("voice", "голос", "The human voice.")?;
        let (en, ru, credit, _) = examples
            .into_iter()
            .find(|r| r.3)
            .context("Нет примера для voice")?;
        let entry = Entry {
            word: "voice".into(),
            meaning: "голос".into(),
            context: "The human voice.".into(),
            en,
            ru,
            credit,
            ..Default::default()
        };
        lib.save(&entry)?;
        lib.save(&entry)?;
        let rows = lib.rows()?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].context, entry.context);
        lib.grade(&rows[0], Rating::Easy, false)?;
        assert!(lib.grade(&rows[0], Rating::Again, false).is_err());
        drop(lib);
        let lib = Library::open(&root)?;
        let rows = lib.rows()?;
        assert_eq!(rows[0].reviews, 1);
        assert!(rows[0].due > Utc::now().timestamp());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}

#[cfg(test)]
mod anki_compatibility_tests {
    use super::*;
    #[test]
    fn fsrs6_memory_matches_the_crate_pinned_by_anki_26_09_5() -> Result<()> {
        let reference = anki_fsrs::FSRS::default();
        let ours = scheduler(&[]);
        assert_eq!(ours.version(), fsrs::ModelVersion::Fsrs6);
        let mut a = None;
        let mut b = None;
        for (days, rating) in [
            (0, 1),
            (0, 3),
            (1, 2),
            (4, 3),
            (10, 4),
            (35, 1),
            (0, 3),
            (2, 3),
        ] {
            let sa = ours.next_states(a, 0.9, days)?;
            let sb = reference.next_states(b, 0.9, days)?;
            for (x, y) in [
                (&sa.again, &sb.again),
                (&sa.hard, &sb.hard),
                (&sa.good, &sb.good),
                (&sa.easy, &sb.easy),
            ] {
                assert!((x.interval - y.interval).abs() < 0.0001);
                assert!((x.memory.stability - y.memory.stability).abs() < 0.0001);
                assert!((x.memory.difficulty - y.memory.difficulty).abs() < 0.0001);
            }
            a = Some(match rating {
                1 => sa.again.memory,
                2 => sa.hard.memory,
                3 => sa.good.memory,
                _ => sa.easy.memory,
            });
            b = Some(match rating {
                1 => sb.again.memory,
                2 => sb.hard.memory,
                3 => sb.good.memory,
                _ => sb.easy.memory,
            });
        }
        Ok(())
    }
    #[test]
    fn learning_and_lapses_follow_anki_default_steps() -> Result<()> {
        let f = scheduler(&[]);
        let now = Utc::now();
        let (_, new) = advance(&f, None, now, Rating::Again, false, 0.9, None)?;
        assert_eq!(new - now.timestamp(), 60);
        let (learning, _) = advance(&f, None, now, Rating::Good, false, 0.9, None)?;
        assert_eq!(learning.step, 1);
        let (hard, due) = advance(&f, Some(learning), now, Rating::Hard, false, 0.9, None)?;
        assert_eq!((hard.step, due - now.timestamp()), (1, 600));
        let (graduated, _) = advance(&f, Some(learning), now, Rating::Good, false, 0.9, None)?;
        assert_eq!(graduated.step, 2);
        let (lapsed, due) = advance(&f, Some(graduated), now, Rating::Again, false, 0.9, None)?;
        assert!(lapsed.relearning && lapsed.step < 2);
        assert_eq!(due - now.timestamp(), 600);
        let (hard, due) = advance(&f, Some(lapsed), now, Rating::Hard, false, 0.9, None)?;
        assert!(hard.relearning);
        assert_eq!(due - now.timestamp(), 900);
        let (relearned, _) = advance(&f, Some(lapsed), now, Rating::Good, false, 0.9, None)?;
        assert!(!relearned.relearning && relearned.step == 2);
        Ok(())
    }
    #[test]
    fn learning_crossing_rollover_uses_the_next_study_day() -> Result<()> {
        use chrono::TimeZone;
        let at = chrono::Local
            .with_ymd_and_hms(2026, 12, 8, 3, 59, 30)
            .earliest()
            .unwrap()
            .with_timezone(&Utc);
        let (m, due) = advance(&scheduler(&[]), None, at, Rating::Again, false, 0.9, None)?;
        assert_eq!(m.interval_secs, 86400);
        assert_eq!(
            chrono::DateTime::from_timestamp(due, 0)
                .unwrap()
                .with_timezone(&chrono::Local)
                .time(),
            chrono::NaiveTime::from_hms_opt(4, 0, 0).unwrap()
        );
        assert_eq!(
            preview_intervals(&scheduler(&[]), None, at, 0.9, false)?[0],
            86400
        );
        Ok(())
    }

    #[test]
    fn timed_reviews_preserve_order_history_and_duration_on_restart() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-anki-log-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.save(&Entry {
            word: "history".into(),
            meaning: "история".into(),
            en: "test".into(),
            ru: "test".into(),
            ..Default::default()
        })?;
        let card = lib.rows()?.remove(0);
        lib.grade_timed(&card, Rating::Again, false, Some(&crate::timing::Timing { active_ms: 90000, wall_ms: 90000, ..Default::default() }))?;
        let card = lib.rows()?.remove(0);
        lib.grade_timed(&card, Rating::Good, false, Some(&crate::timing::Timing { think_ms: 800, answer_ms: 400, active_ms: 1200, wall_ms: 1500, ..Default::default() }))?;
        let events = crate::statistics::review_events(&lib.db, crate::statistics::Scope::All)?;
        assert_eq!(
            events.iter().map(|e| e.rating).collect::<Vec<_>>(),
            [Rating::Again, Rating::Good]
        );
        assert_eq!(events[0].duration_ms, Some(60000));
        assert_eq!(events[1].duration_ms, Some(1200));
        let before: Vec<(String, String)> = lib
            .db
            .prepare("SELECT id,log FROM reviews ORDER BY id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(lib);
        let lib = Library::open(&root)?;
        let after: Vec<(String, String)> = lib
            .db
            .prepare("SELECT id,log FROM reviews ORDER BY id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(before, after);
        assert_eq!(lib.daily_progress()?.1, 2);
        let samples = Library::training_items(&lib.db)?;
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].reviews.last().unwrap().rating, 3);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
