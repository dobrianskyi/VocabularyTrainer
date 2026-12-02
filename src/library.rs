use anyhow::{Context, Result, ensure};
use chrono::Utc;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use rust_stemmers::{Algorithm, Stemmer};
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
    fn number(self) -> u32 {
        match self {
            Rating::Again => 1,
            Rating::Hard => 2,
            Rating::Good => 3,
            Rating::Easy => 4,
        }
    }
    fn label(self) -> &'static str {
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
fn migrate_schedules(db: &Connection) -> Result<()> {
    let fsrs = scheduler(&load_weights(db));
    for (table, key, log, link) in [
        ("cards", "id", "reviews", "card"),
        ("reverse_study", "card", "reverse_reviews", "card"),
        ("grammar_schedule", "prompt", "grammar_reviews", "prompt"),
    ] {
        let select = if table == "cards" {
            format!("SELECT {key},schedule,priority FROM {table}")
        } else if table == "reverse_study" {
            format!("SELECT b.{key},b.schedule,coalesce(c.priority,0) FROM {table} b LEFT JOIN cards c ON c.id=b.{key}")
        } else {
            format!("SELECT {key},schedule,0 FROM {table}")
        };
        let rows: Vec<(String, Option<String>, i8)> = db
            .prepare(&select)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, schedule, priority) in rows {
            if schedule
                .as_deref()
                .map(|s| serde_json::from_str::<Memory>(s).is_ok())
                .unwrap_or(false)
            {
                continue;
            }
            let retention = if priority == 1 { 0.93 } else { 0.9 };
            let rows: Vec<(String, i64, bool)> = db
                .prepare(&format!(
                    "SELECT rating,reviewed,coalesce(json_extract(log,'$.hint_used'),0) FROM {log} WHERE {link}=? ORDER BY reviewed,id"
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
            let (memory, due) = rebuild_memory(&fsrs, retention, &history, &id);
            db.execute(
                &format!("UPDATE {table} SET schedule=?,due=? WHERE {key}=?"),
                params![serde_json::to_string(&memory)?, due, id],
            )?;
        }
    }
    Ok(())
}

/// Stored scheduling state: FSRS-7 memory plus the review time that the next
/// elapsed interval is measured from.
#[derive(Clone, Copy, Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Memory {
    pub(crate) stability: f32,
    pub(crate) difficulty: f32,
    pub(crate) stability_fast: f32,
    pub(crate) last_review: Option<i64>,
    /// 0 = first learning step, 1 = second learning step, 2 = graduated.
    /// Stored schedules written before the step field existed are graduated.
    #[serde(default = "graduated_step")]
    pub(crate) step: u8,
}

fn graduated_step() -> u8 {
    2
}

/// Deterministic fuzz for day-scale intervals, so cards learned together
/// spread over neighbouring days instead of piling onto one. Sub-day
/// learning steps are never touched. The seed is derived from the review
/// itself, so grading and sync replay — which see the same stored review —
/// compute the identical interval on every device.
pub(crate) fn fuzz_days(interval: f32, seed: &str) -> f32 {
    if interval < 1.0 {
        return interval;
    }
    let (floor, cap, ratio) = if interval < 2.5 {
        (1.0, 2.5, 0.2)
    } else if interval < 7.0 {
        (2.5, 7.0, 0.15)
    } else if interval < 20.0 {
        (7.0, 20.0, 0.10)
    } else {
        (20.0, f32::MAX, 0.05)
    };
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in seed.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0xbf58476d1ce4e5b9);
    hash ^= hash >> 27;
    hash = hash.wrapping_mul(0x94d049bb133111eb);
    hash ^= hash >> 31;
    let fraction = (hash as f64 / u64::MAX as f64) as f32;
    let low = (interval * (1.0 - ratio)).max(floor);
    low + fraction * ((interval * (1.0 + ratio)).min(cap) - low).max(0.0)
}

/// Scheduler from the personalized weights, or FSRS-7 defaults before the
/// optimizer has enough history.
pub(crate) fn scheduler(weights: &[f32]) -> fsrs::FSRS {
    fsrs::FSRS::new(weights).unwrap_or_default()
}

/// Personalized weights shared through the sync file. Invalid or missing
/// rows mean FSRS-7 defaults.
pub(crate) fn load_weights(db: &Connection) -> Vec<f32> {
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
    if weights.is_empty() || fsrs::FSRS::new(&weights).is_err() {
        vec![]
    } else {
        weights
    }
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
    Ok((memory, due, serde_json::json!({"hint_used": hinted})))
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
    let effective = if hinted && rating != Rating::Again {
        Rating::Hard
    } else {
        rating
    };
    let step = state.map_or(0, |m| m.step);
    let elapsed = state.and_then(|m| m.last_review).map_or(0.0, |t| {
        ((now.timestamp() - t) as f32 / 86400.0).max(0.0)
    });
    // A stored but never reviewed state counts as a new card.
    let memory = state
        .filter(|m| m.last_review.is_some())
        .map(|m| fsrs::MemoryState {
            stability: m.stability,
            difficulty: m.difficulty,
            stability_fast: m.stability_fast,
        });
    let states = fsrs.next_states_with_elapsed_days(memory, retention, elapsed)?;
    let item = match effective {
        Rating::Again => &states.again,
        Rating::Hard => &states.hard,
        Rating::Good => &states.good,
        Rating::Easy => &states.easy,
    };
    // Short learning steps keep a new word from jumping straight to a
    // multi-day or multi-week interval. Once graduated, FSRS-7 decides.
    let minute = 1.0 / 1440.0;
    let (next_step, interval) = if step >= 2 {
        match effective {
            // A lapse starts a short relearning step; the next Good graduates
            // it again after a day.
            Rating::Again => (1, 10.0 * minute),
            _ => (2, item.interval),
        }
    } else {
        match (step, effective) {
            (0, Rating::Again) => (0, 5.0 * minute),
            (0, Rating::Hard) => (0, 10.0 * minute),
            (0, Rating::Good) => (1, 10.0 * minute),
            (0, Rating::Easy) => (2, 4.0),
            (_, Rating::Again) => (0, 5.0 * minute),
            (_, Rating::Hard) => (1, 10.0 * minute),
            (_, Rating::Good) => (2, 1.0),
            (_, Rating::Easy) => (2, 4.0),
        }
    };
    let interval = interval.max(0.0).min(36500.0);
    let due = now.timestamp()
        + seed.map_or(interval, |seed| fuzz_days(interval, seed)).mul_add(86400.0, 0.0) as i64;
    let memory = Memory {
        stability: item.memory.stability,
        difficulty: item.memory.difficulty,
        stability_fast: item.memory.stability_fast,
        last_review: Some(now.timestamp()),
        step: next_step,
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
    for (slot, rating) in intervals.iter_mut().zip([
        Rating::Again,
        Rating::Hard,
        Rating::Good,
        Rating::Easy,
    ]) {
        let (_, due) = advance(fsrs, state, now, rating, hinted, retention, None)?;
        *slot = (due - now.timestamp()).max(0);
    }
    Ok(intervals)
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
    pub views: i64,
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

pub struct Library {
    pub db: Connection,
    examples: Connection,
    #[cfg(not(target_os = "android"))]
    assets: PathBuf,
    pub lexicon: crate::lexicon::Lexicon,
    ranks: HashMap<String, usize>,
    pub ipa: HashMap<String, String>,
}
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
        let db = Connection::open(root.join("trainer.sqlite3"))?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        let migration = db.unchecked_transaction()?;
        migration.execute_batch(include_str!("schema.sql"))?;
        if !migration.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('study_settings') WHERE name='new_limit')",[],|r|r.get::<_,bool>(0))? {
            migration.execute_batch("ALTER TABLE study_settings ADD COLUMN new_limit INTEGER NOT NULL DEFAULT 3 CHECK(new_limit BETWEEN 0 AND 100)")?;
        }
        if !migration.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('study_settings') WHERE name='recall_goal')",[],|r|r.get::<_,bool>(0))? {
            migration.execute_batch("ALTER TABLE study_settings ADD COLUMN recall_goal INTEGER NOT NULL DEFAULT 5 CHECK(recall_goal BETWEEN 1 AND 50);
                UPDATE study_settings SET daily_limit=max(daily_limit,50),new_limit=CASE WHEN new_limit=3 THEN 50 ELSE new_limit END")?;
        }
        migration.commit()?;
        migrate_schedules(&db)?;
        #[cfg(target_os = "android")]
        let assets = data_root()?.join("assets");
        #[cfg(not(target_os = "android"))]
        let assets = std::env::var_os("VT_ASSETS")
            .map(PathBuf::from)
            .or_else(|| option_env!("VT_SYSTEM_ASSETS").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"));
        let examples = Connection::open_with_flags(
            assets.join("examples.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let ranks = include_str!("../assets/english-frequency.txt")
            .lines()
            .enumerate()
            .map(|(i, w)| (w.into(), i + 1))
            .collect();
        let s = crate::lexicon::unpack(include_bytes!("../assets/pronunciation.tsv.gz"))?;
        Ok(Self {
            #[cfg(not(target_os = "android"))]
            assets,
            lexicon: crate::lexicon::Lexicon::load()?,
            db,
            examples,
            ranks,
            ipa: s
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        })
    }
    // RivPlayer uses the displayed form and counts a contraction in the rarer
    // of its two OpenSubtitles groups (e.g. "don" and "'t").
    pub fn displayed_rank(&self, word: &str) -> Option<u32> {
        let word = word.to_lowercase().replace('’', "'");
        let rank = self.ranks.get(&word).or_else(|| {
            let (base, suffix) = word.split_at(word.find('\'')?);
            Some(self.ranks.get(base)?.max(self.ranks.get(suffix)?))
        })?;
        Some(*rank as u32)
    }
    fn frequency_rank(&self, token: &str) -> Option<usize> {
        let w = token.to_lowercase();
        [
            Some(w.as_str()),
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
                if rank > 2000 {
                    return None;
                }
                let familiar = forms
                    .iter()
                    .flatten()
                    .any(|w| knowledge.familiar.contains(*w));
                if !familiar {
                    inferred += 1;
                    blue += usize::from(rank > 1000);
                }
                total += 1;
            }
        }
        Some((
            blue,
            if total == 0 {
                100
            } else {
                100 * inferred / total
            },
        ))
    }
    pub(crate) fn curated<'a>(
        &self,
        word: &'a str,
        meaning: &'a str,
    ) -> impl Iterator<Item = (&'static str, &'static str)> + 'a {
        include_str!("../assets/lesson-examples.tsv")
            .lines()
            .filter_map(move |line| {
                let mut f = line.split('\t');
                let (w, m, en, ru) = (f.next()?, f.next()?, f.next()?, f.next()?);
                (w == word && meaning.split([',', ';']).any(|g| g.trim() == m)).then_some((en, ru))
            })
    }

    pub fn suggest(
        &self,
        w: &str,
        m: &str,
        source: &str,
    ) -> Result<Vec<(String, String, String, bool)>> {
        self.suggest_with_knowledge(w, m, source, &WordKnowledge::load(&self.db)?)
    }
    fn suggest_with_knowledge(
        &self,
        w: &str,
        m: &str,
        source: &str,
        knowledge: &WordKnowledge,
    ) -> Result<Vec<(String, String, String, bool)>> {
        let stem = Stemmer::create(Algorithm::Russian);
        let stems = |s: &str| {
            normalize(s)
                .split(|c: char| !c.is_alphabetic())
                .filter(|w| w.len() > 1)
                .map(|w| stem.stem(w).into_owned())
                .collect::<HashSet<_>>()
        };
        let target = stems(m);
        let mut stmt = self
            .examples
            .prepare("SELECT en,ru,credit FROM examples WHERE examples MATCH ? LIMIT 600")?;
        let query = format!("\"{}\"", w.replace('"', "\"\""));
        let mut pairs = Vec::new();
        for row in stmt.query_map([query], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (en, ru, credit) = row?;
            let Some(blue) = self.support_words(&en, w, knowledge) else {
                continue;
            };
            if !self.lexicon.matches_example_part(&en, w, m) {
                continue;
            }
            let matched = target.intersection(&stems(&ru)).count();
            let score = (
                matched > 0 || normalize(&en) == normalize(source),
                std::cmp::Reverse(blue),
                normalize(&en) == normalize(source),
                matched,
                std::cmp::Reverse(en.split_whitespace().count().abs_diff(5)),
            );
            pairs.push((score, en, ru, credit));
        }
        pairs.sort_by(|a, b| b.0.cmp(&a.0));
        let mut seen = HashSet::new();
        Ok(pairs
            .into_iter()
            .filter(|p| seen.insert(p.1.clone()))
            .take(12)
            .map(|(s, e, r, c)| (e, r, c, s.0))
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
                tx.execute("INSERT INTO cards(id,word,meaning,en,ru,credit,schedule,due,rank) VALUES(?,?,?,?,?,?,?,?,?)",params![id,w,m,e.en.trim(),e.ru.trim(),e.credit,serde_json::to_string(&Memory::default())?,Utc::now().timestamp(),self.ranks.get(&w).map(|r| *r as i64)])?;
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
    pub fn example_translation(&self, word: &str, sense: &crate::lexicon::Sense) -> Option<String> {
        if sense.example.is_empty() {
            return None;
        }
        include_str!("../assets/dictionary-translations.tsv")
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(en, _)| *en == sense.example)
            .map(|(_, ru)| ru.to_owned())
            .or_else(|| {
                self.db.query_row(
                "SELECT ru FROM dictionary_entries WHERE word=? AND meaning=? AND en=? AND ru<>''",
                params![word, sense.meaning, sense.example], |r| r.get(0)
            ).optional().ok().flatten()
            })
    }
    // Keep hover lookup bounded even for very common words in the subtitle corpus.
    pub fn hover_example(&self, word: &str, meaning: &str) -> Result<Option<(String, String)>> {
        let mut stmt = self
            .examples
            .prepare_cached("SELECT en,ru FROM examples WHERE examples MATCH ? LIMIT 80")?;
        let query = format!("\"{}\"", word.replace('"', "\"\""));
        let candidates = stmt.query_map([query], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut best = None;
        let knowledge = WordKnowledge::default();
        for pair in candidates {
            let (en, ru) = pair?;
            if let Some((blue, _)) = self.support_words(&en, word, &knowledge)
                && self.lexicon.span(&ru, meaning, true).is_some()
                && self.lexicon.matches_example_part(&en, word, meaning)
            {
                let score = (blue, en.split_whitespace().count().abs_diff(5));
                if best.as_ref().is_none_or(|(old, _)| score < *old) {
                    best = Some((score, (en, ru)));
                }
            }
        }
        Ok(best.map(|(_, pair)| pair))
    }

    fn prepare_dictionary(&self, words: &[(String, String)]) -> Result<()> {
        let reviewed: HashMap<_, _> = include_str!("../assets/dictionary-translations.tsv")
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .collect();
        let tx = self.db.unchecked_transaction()?;
        for (word, meaning) in words {
            let Some(sense) = self.lexicon.sense(word, meaning) else {
                continue;
            };
            tx.execute("INSERT OR IGNORE INTO dictionary_entries(word,meaning,pos,ipa,en,ru) VALUES(?,?,?,?,?,?)",
                params![normalize(word),normalize(meaning),sense.pos,sense.ipa,sense.example,reviewed.get(sense.example.as_str()).copied().unwrap_or("")])?;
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
            let translations = self.translate(&missing)?;
            let tx = self.db.unchecked_transaction()?;
            for (en, ru) in missing.iter().zip(translations) {
                tx.execute(
                    "UPDATE dictionary_entries SET ru=? WHERE en=? AND ru=''",
                    params![ru.trim(), en],
                )?;
            }
            tx.commit()?;
            Ok(())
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
            let generated = !e.credit.is_empty()
                || self
                    .curated(&e.word, &e.meaning)
                    .any(|pair| pair == (e.en.as_str(), e.ru.as_str()));
            let word_only = e.en == e.word && e.ru == e.meaning;
            if e.en.is_empty()
                || word_only
                || (generated
                    && (self.support_words(&e.en, &e.word, &knowledge).is_none()
                        || !self
                            .lexicon
                            .matches_example_part(&e.en, &e.word, &e.meaning)))
            {
                let old = (e.en.clone(), e.ru.clone(), e.credit.clone());
                self.pick_sentence(&mut e, &knowledge)?;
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
            let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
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
    fn pick_sentence(&self, e: &mut Entry, knowledge: &WordKnowledge) -> Result<()> {
        let word = normalize(&e.word);
        let meaning = normalize(&e.meaning);
        let dictionary = self
            .db
            .query_row(
                "SELECT en,ru FROM dictionary_entries WHERE word=? AND meaning=? AND ru<>''",
                params![word, meaning],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let mut candidates = self
            .curated(&word, &meaning)
            .map(|(en, ru)| (en.to_owned(), ru.to_owned(), String::new()))
            .collect::<Vec<_>>();
        if let Some((en, ru)) = dictionary
            && self.lexicon.matches_example_part(&en, &word, &meaning)
        {
            candidates.push((en, ru, DICTIONARY_CREDIT.to_owned()));
        }
        candidates.extend(
            self.suggest_with_knowledge(&word, &meaning, &e.context, knowledge)?
                .into_iter()
                .filter(|p| p.3)
                .map(|(en, ru, c, _)| (en, ru, c)),
        );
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
    pub fn add_dictionary_word(&self, word: &str, meaning: &str) -> Result<(String, bool)> {
        ensure!(
            self.lexicon.sense(word, meaning).is_some(),
            "Dictionary entry unavailable"
        );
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
        let mut stmt = self.db.prepare(
            "SELECT id,word,meaning,en,ru,priority,due,reviews,
            coalesce((SELECT sentence FROM contexts WHERE card=c.id ORDER BY rowid LIMIT 1),''),
            rank,credit,views,(SELECT max(reviewed) FROM active_word_history WHERE card=c.id),
            coalesce((SELECT rating IN ('Ещё раз','Again') FROM active_word_history WHERE card=c.id
                ORDER BY reviewed DESC,seq DESC LIMIT 1),0),reverse,other_reviews,other_due
            FROM study_cards c ORDER BY priority DESC,coalesce(rank,5001),due,seq",
        )?;
        let mut entries: Vec<Entry> = stmt
            .query_map([], |r| {
                Ok(Entry {
                    id: r.get(0)?,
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
                    reverse: r.get(14)?,
                    other_reviews: r.get(15)?,
                    other_due: r.get(16)?,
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
            e.examples.retain(|(en, _, _)| {
                self.support_words(en, &e.word, &knowledge).is_some()
                    && self.lexicon.matches_example_part(en, &e.word, &e.meaning)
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
    /// plus the learning step the card is on. Easy stays hidden below step 2.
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
        let retention = if e.priority == 1 { 0.93 } else { 0.9 };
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
                .curated(&e.word, &gloss)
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
                primary = en.into();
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
                    self.suggest_with_knowledge(&e.word, &e.meaning, "", &knowledge)?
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
        let sentences: Vec<String> = self.db.prepare("SELECT DISTINCT sentence FROM contexts WHERE sentence <> '' AND sentence NOT IN (SELECT sentence FROM video_translations)")?
            .query_map([], |r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
        if sentences.is_empty() {
            return Ok(());
        }
        let translated = self.translate(&sentences)?;
        let tx = self.db.unchecked_transaction()?;
        for (en, ru) in sentences.iter().zip(translated) {
            tx.execute(
                "INSERT OR IGNORE INTO video_translations VALUES(?,?)",
                params![en, ru.trim()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    fn model_dir(&self) -> Result<PathBuf> {
        Ok(std::env::var_os("VT_BERGAMOT")
            .map(PathBuf::from)
            .unwrap_or(data_root()?.join("rivplayer-experiments/bergamot-en-ru")))
    }
    #[cfg(not(target_os = "android"))]
    fn translate(&self, sentences: &[String]) -> Result<Vec<String>> {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let dir = self.model_dir()?;
        ensure!(
            dir.join("worker.js").is_file(),
            "Local translation model not found in {}",
            dir.display()
        );
        let mut child = Command::new("node")
            .arg(self.assets.join("translate.cjs"))
            .arg(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("stdin")?
            .write_all(&serde_json::to_vec(&sentences)?)?;
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "Mozilla translation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let translated: Vec<String> = serde_json::from_slice(&output.stdout)?;
        ensure!(
            translated.len() == sentences.len() && translated.iter().all(|s| !s.trim().is_empty()),
            "Mozilla returned an incomplete translation"
        );
        Ok(translated)
    }
    pub fn daily_progress(&self) -> Result<(u32, u32)> {
        // Again is a same-day retry, not a completed review: failing never
        // spends the daily review budget.
        Ok(self.db.query_row("SELECT daily_limit,(SELECT count(*) FROM word_history WHERE rating NOT IN ('Ещё раз','Again') AND reviewed >= unixepoch('now','localtime','start of day','utc') AND reviewed < unixepoch('now','localtime','start of day','+1 day','utc')) FROM study_settings WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?)))?)
    }
    pub fn new_progress(&self) -> Result<(u32, u32)> {
        Ok(self.db.query_row("SELECT new_limit,(SELECT count(*) FROM (SELECT min(reviewed) AS first FROM word_history GROUP BY card) WHERE first>=unixepoch('now','localtime','start of day','utc') AND first<unixepoch('now','localtime','start of day','+1 day','utc')) FROM study_settings WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?)))?)
    }
    /// New-card quota: rated introductions today, additions still waiting,
    /// and the daily limit.
    pub fn new_quota(&self) -> Result<(u32, u32, u32)> {
        let (limit, done) = self.new_progress()?;
        let pending: u32 = self.db.query_row(
            "SELECT count(*) FROM study_cards WHERE reviews=0 AND other_reviews=0 AND due>=unixepoch('now','localtime','start of day','utc') AND priority>=0 AND ru<>''",
            [],
            |r| r.get(0),
        )?;
        Ok((done, pending, limit))
    }
    /// Share of successful reviews over the last 30 days, active direction.
    /// None before any reviews.
    pub fn retention_30d(&self) -> Result<Option<f64>> {
        let (total, passed): (i64, i64) = self.db.query_row(
            "SELECT count(*),coalesce(sum(rating NOT IN ('Ещё раз','Again')),0) FROM active_word_history WHERE reviewed>=unixepoch('now','utc','-30 days')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((total > 0).then(|| passed as f64 / total as f64))
    }
    /// Cards due within the next `days` days, including the overdue backlog.
    pub fn due_forecast(&self, days: i64) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT count(*) FROM study_cards WHERE priority>=0 AND ru<>'' AND due<=unixepoch('now','utc')+?*86400",
            [days],
            |r| r.get::<_, i64>(0),
        )?)
    }
    /// Cards failed four or more times: word, meaning and Again count.
    pub fn leeches(&self, limit: i64) -> Result<Vec<(String, String, i64)>> {
        self.db
            .prepare(
                "SELECT c.word,c.meaning,count(*) FROM active_word_history r JOIN cards c ON c.id=r.card
                 WHERE r.rating IN ('Ещё раз','Again') GROUP BY r.card HAVING count(*)>=4 ORDER BY count(*) DESC LIMIT ?",
            )?
            .query_map([limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }
    /// One FSRSItem per studied card and direction, in chronological order.
    /// Grammar drills are excluded: their rounds follow different dynamics.
    pub(crate) fn training_items(db: &Connection) -> Result<Vec<fsrs::FSRSItem>> {
        let rows: Vec<(String, i64, String, i64)> = db
            .prepare(
                "SELECT card,reverse,rating,reviewed FROM word_history ORDER BY card,reverse,reviewed,seq",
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
                    ((reviewed - prev) as f32 / 86400.0).max(0.0)
                };
                first = false;
                prev = reviewed;
                reviews.push(fsrs::FSRSReview {
                    rating: rating_label(&label)?.number(),
                    delta_t: delta,
                });
            }
            items.push(fsrs::FSRSItem { reviews });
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
    /// Refit the model once enough fresh history accumulated. Returns true
    /// when new weights were stored. With days-old history this is a no-op:
    /// personalization activates by itself as reviews pile up.
    pub fn maybe_optimize(db: &Connection) -> Result<bool> {
        const MIN_ITEMS: usize = 200;
        const MIN_NEW_REVIEWS: i64 = 100;
        const MIN_INTERVAL_SECS: i64 = 7 * 86400;
        let items = Self::training_items(db)?;
        if items.len() < MIN_ITEMS {
            return Ok(false);
        }
        let total: i64 = items.iter().map(|i| i.reviews.len() as i64).sum();
        let (last_at, last_total): (i64, i64) = db
            .query_row(
                "SELECT coalesce(max(updated_at),0),coalesce(max(reviews),0) FROM fsrs_weights WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0));
        let now = Utc::now().timestamp();
        if total - last_total < MIN_NEW_REVIEWS || now - last_at < MIN_INTERVAL_SECS {
            return Ok(false);
        }
        let params = fsrs::compute_parameters(fsrs::ComputeParametersInput {
            train_set: items,
            enable_short_term: true,
            ..Default::default()
        })?;
        db.execute(
            "INSERT INTO fsrs_weights(id,params,updated_at,reviews) VALUES(1,?,?,?) ON CONFLICT(id) DO UPDATE SET params=excluded.params,updated_at=excluded.updated_at,reviews=excluded.reviews",
            params![serde_json::to_string(&params)?, now, total],
        )?;
        Ok(true)
    }
    pub fn planned_round(
        &self,
        day: chrono::NaiveDate,
        practice: bool,
    ) -> Result<Vec<(String, bool)>> {
        let date = day.to_string();
        let tx = self.db.unchecked_transaction()?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM active_round_plan WHERE day=?)",
            [&date],
            |r| r.get::<_, bool>(0),
        )? {
            let reverse: bool =
                tx.query_row("SELECT reverse FROM presentation_settings", [], |r| {
                    r.get(0)
                })?;
            let table = if reverse {
                "reverse_round_plan"
            } else {
                "round_plan"
            };
            tx.execute(
                &format!(
                    "INSERT INTO {table}(day,card,initial_reviews)
                SELECT ?1,id,reviews FROM study_cards WHERE priority>=0 AND ru<>'' AND
                ((reviews>0 AND date(due,'unixepoch','localtime')=?1) OR reviews=0)
                ORDER BY (reviews>0) DESC,priority DESC,coalesce(rank,5001),due,seq LIMIT 5"
                ),
                [&date],
            )?;
        }
        let ids=tx.prepare("SELECT c.id,c.reviews=0 AND c.other_reviews=0 FROM active_round_plan p JOIN study_cards c ON c.id=p.card WHERE p.day=? AND c.priority>=0 AND c.ru<>'' AND (? OR c.reviews=p.initial_reviews) ORDER BY p.seq")?.query_map(params![date,practice],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        tx.commit()?;
        Ok(ids)
    }
    pub fn record_view(&self, id: &str, reverse: bool) -> Result<i64> {
        if reverse {
            return Ok(self.db.query_row("INSERT INTO reverse_study(card,views) VALUES(?,1) ON CONFLICT(card) DO UPDATE SET views=views+1 RETURNING views", [id], |r| r.get(0))?);
        }
        Ok(self.db.query_row("INSERT INTO study_views(card,total) VALUES(?,1) ON CONFLICT(card) DO UPDATE SET total=total+1 RETURNING total",[id],|r|r.get(0))?)
    }
    pub fn grade(&self, e: &Entry, rating: Rating, hinted: bool) -> Result<()> {
        let weights = load_weights(&self.db);
        let tx = self.db.unchecked_transaction()?;
        let (limit, done) = self.daily_progress()?;
        // The latest review in the active direction tells whether this card
        // is being finished after a same-day miss. Such passes may exceed the
        // daily limit, and Again itself never spends it.
        let retrying: bool = tx
            .query_row(
                "SELECT rating IN ('Ещё раз','Again') FROM active_word_history WHERE card=? ORDER BY reviewed DESC,seq DESC LIMIT 1",
                [&e.id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if rating != Rating::Again && !retrying {
            ensure!(done < limit, "Daily review limit reached");
        }
        let (reverse, reviews, other_reviews, priority): (bool, i64, i64, i8) = tx.query_row(
            "SELECT reverse,reviews,other_reviews,priority FROM study_cards WHERE id=?",
            [&e.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        ensure!(
            reverse == e.reverse && reviews == e.reviews && priority >= 0,
            "Card or direction changed"
        );
        if reviews == 0 && other_reviews == 0 {
            let (limit, done) = self.new_progress()?;
            ensure!(done < limit, "Daily new-card limit reached");
        }
        let history = if reverse {
            "reverse_reviews"
        } else {
            "reviews"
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
        let retention = if priority == 1 { 0.93 } else { 0.9 };
        let state = match json.as_deref().map(|s| serde_json::from_str::<Memory>(s)) {
            None => None,
            Some(Ok(memory)) => Some(memory),
            // Schedules stored by older app versions are replayed once with
            // the current model; the row is rewritten below.
            Some(Err(_)) => {
                let rows: Vec<(String, i64, bool)> = tx
                    .prepare(&format!(
                        "SELECT rating,reviewed,coalesce(json_extract(log,'$.hint_used'),0) FROM {table} WHERE card=? ORDER BY reviewed,id",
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
        let (memory, due, log) =
            schedule_review(&fsrs, state, now, rating, hinted, retention, &seed)?;
        ensure!(
            tx.execute(
                if reverse { "UPDATE reverse_study SET schedule=?,due=?,reviews=reviews+1 WHERE card=? AND reviews=?" } else { "UPDATE cards SET schedule=?,due=?,reviews=reviews+1 WHERE id=? AND reviews=? AND priority>=0" },
                params![serde_json::to_string(&memory)?, due, e.id, e.reviews]
            )? == 1,
            "Card already reviewed or paused"
        );
        tx.execute(
            &format!("INSERT INTO {history} VALUES(lower(hex(randomblob(16))),?,?,?,?,?)"),
            params![
                e.id,
                rating.label(),
                now.timestamp(),
                due,
                serde_json::to_string(&log)?
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn simple_vocabulary_in_drills_and_word_cards() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-common-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let old = "Her former friends now avoid her";
        let knowledge = WordKnowledge::default();
        assert!(lib.support_words(old, "avoid", &knowledge).is_none());
        assert_eq!(
            lib.support_words("I try to avoid him.", "avoid", &knowledge),
            Some((0, 100))
        );
        lib.save(&Entry {
            word: "avoid".into(),
            meaning: "избегать".into(),
            en: old.into(),
            ru: "Ее бывшие друзья теперь избегают ее".into(),
            credit: DICTIONARY_CREDIT.into(),
            ..Default::default()
        })?;
        let before = lib.rows()?.remove(0);
        lib.refresh_dictionary()?;
        let after = lib.rows()?.remove(0);
        assert_eq!(after.en, "I try to avoid him.");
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
            );
        assert!(sentences.clone().all(|s| s.split_whitespace().count() <= 9));
        let rare: std::collections::BTreeSet<_> = sentences
            .flat_map(|s| s.split(|c: char| !c.is_alphabetic()))
            .filter(|s| !s.is_empty() && lib.frequency_rank(s).unwrap_or(usize::MAX) > 3000)
            .collect();
        assert!(rare.is_empty(), "Outside the top 3,000: {rare:?}");
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn hint_counts_as_hard_and_preserves_the_rating() -> Result<()> {
        let fsrs = scheduler(&[]);
        let now = Utc::now();
        // A hinted review schedules exactly like the same review without a
        // hint one step down; Again is unaffected.
        for (pressed, hinted, reference) in [
            (Rating::Good, true, Rating::Hard),
            (Rating::Easy, true, Rating::Hard),
            (Rating::Hard, true, Rating::Hard),
            (Rating::Again, true, Rating::Again),
        ] {
            let (m1, d1, _) = schedule_review(&fsrs, None, now, pressed, hinted, 0.9, "k")?;
            let (m2, d2, _) =
                schedule_review(&fsrs, None, now, reference, false, 0.9, "k")?;
            assert_eq!((m1, d1), (m2, d2), "{pressed:?} with hint");
        }
        // Hinted Easy must not buy the four-day interval.
        let (_, hinted_due, _) = schedule_review(&fsrs, None, now, Rating::Easy, true, 0.9, "k")?;
        let (_, plain_due, _) = schedule_review(&fsrs, None, now, Rating::Easy, false, 0.9, "k")?;
        assert!(hinted_due < plain_due);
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
    fn tomorrow_round_keeps_its_cards_after_early_grading_and_restart() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-tomorrow-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for word in ["apple", "pear"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "meaning".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
        }
        let day = chrono::Local::now().date_naive().succ_opt().unwrap();
        let plan = lib.planned_round(day, false)?;
        assert_eq!(plan.len(), 2);
        let first = lib.rows()?.into_iter().find(|e| e.id == plan[0].0).unwrap();
        lib.grade(&first, Rating::Easy, false)?;
        drop(lib);
        let lib = Library::open(&root)?;
        assert_eq!(lib.planned_round(day, false)?, plan[1..]);
        let replay = lib.planned_round(day, true)?;
        assert_eq!(replay.len(), 2);
        assert_eq!(replay[0].0, first.id);
        assert_eq!(lib.daily_progress()?.1, 1);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn fuzz_spreads_batch_learned_cards() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-fuzz-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for word in ["one", "two", "three", "four", "five"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
        }
        let ids: Vec<String> = lib.rows()?.into_iter().map(|e| e.id).collect();
        // Graduate every card with identical Good ratings.
        for _ in 0..2 {
            for id in &ids {
                let card = lib
                    .rows()?
                    .into_iter()
                    .find(|e| &e.id == id)
                    .context("Missing card")?;
                lib.grade(&card, Rating::Good, false)?;
            }
        }
        let dues: std::collections::HashSet<i64> =
            lib.rows()?.into_iter().map(|e| e.due).collect();
        assert!(
            dues.len() > 1,
            "batch cards share one due moment: {dues:?}"
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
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
        assert_eq!(seconds, vec![300, 600, 600, 4 * 86400]);
        lib.grade(&card, Rating::Good, false)?;
        let card = lib.rows()?.remove(0);
        let (step, preview) = lib.rating_preview(&card, false)?;
        assert_eq!(step, 1);
        let seconds: Vec<i64> = preview.into_iter().map(|(_, secs)| secs).collect();
        assert_eq!(seconds, vec![300, 600, 86400, 4 * 86400]);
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
        assert_eq!(lib.new_quota()?, (0, 2, 50));
        let card = lib.rows()?.into_iter().find(|e| e.word == "first").unwrap();
        lib.grade(&card, Rating::Good, false)?;
        assert_eq!(lib.new_quota()?, (1, 1, 50));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn retention_forecast_and_leeches_read_history() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-metrics-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for word in ["easy", "good", "struggle"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
        }
        let grade = |word: &str, rating: Rating| -> Result<()> {
            let card = lib
                .rows()?
                .into_iter()
                .find(|e| e.word == word)
                .unwrap();
            lib.grade(&card, rating, false)
        };
        grade("easy", Rating::Easy)?;
        grade("good", Rating::Good)?;
        grade("struggle", Rating::Again)?;
        for _ in 0..4 {
            grade("struggle", Rating::Again)?;
        }
        let retention = lib.retention_30d()?.context("No retention")?;
        assert!((retention - 2.0 / 7.0).abs() < 1e-9, "retention {retention}");
        assert!(lib.due_forecast(7)? >= 3);
        let leeches = lib.leeches(5)?;
        assert_eq!(leeches.len(), 1);
        assert_eq!((leeches[0].0.as_str(), leeches[0].2), ("struggle", 5));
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
        assert_eq!(interval_text(47 * 3600), "47h");
        assert_eq!(interval_text(48 * 3600), "2d");
        assert_eq!(interval_text(13 * 86400), "13d");
        assert_eq!(interval_text(21 * 86400), "3w");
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
    fn limits_count_first_reviews_and_passes_separately() -> Result<()> {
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
        assert!(lib.grade(&rows[1], Rating::Easy, false).is_err());
        let first = lib
            .rows()?
            .into_iter()
            .find(|r| r.id == rows[0].id)
            .unwrap();
        lib.grade(&first, Rating::Easy, false)?;
        drop(lib);
        let lib = Library::open(&root)?;
        assert_eq!(lib.new_progress()?, (1, 1));
        // Again is a free same-day retry: only the resolving Easy spends the
        // daily budget.
        assert_eq!(lib.daily_progress()?, (2, 1));
        assert!(lib.grade(&rows[1], Rating::Easy, false).is_err());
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
        assert_eq!(
            card.dictionary_example,
            Some((
                "he took the blame for it".into(),
                "Он взял вину за это на себя.".into()
            ))
        );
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
