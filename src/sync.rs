//! A portable, versioned snapshot of user data. Static dictionaries and device
//! paths never enter the exchange file. See SYNC.md for the Android contract.
use crate::library::{Memory, Rating, rating_label, rebuild_memory, schedule_review, scheduler};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Connection, TransactionBehavior, params, params_from_iter,
    types::{Value as Sql, ValueRef},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    path::Path,
    time::Duration,
};

#[cfg(not(target_os = "android"))]
use std::{
    io::Write,
    process::{Command, Stdio},
};

type Row = Map<String, Value>;
type Tables = BTreeMap<String, Vec<Row>>;
const TABLES: &[&str] = &[
    "cards",
    "contexts",
    "reviews",
    "lesson_examples",
    "video_translations",
    "dictionary_entries",
    "study_settings",
    "study_views",
    "round_plan",
    "grammar_practice",
    "grammar_skill",
    "grammar_schedule",
    "grammar_reviews",
    "presentation_settings",
    "discovery_answers",
    "reverse_study",
    "reverse_reviews",
    "reverse_round_plan",
    "fsrs_weights",
];
const REVERSE_TABLES: [&str; 3] = ["reverse_study", "reverse_reviews", "reverse_round_plan"];

#[derive(Serialize, Deserialize, Clone)]
struct Snapshot {
    format: String,
    version: u32,
    generation: u64,
    revision: String,
    parent: Option<String>,
    writers: BTreeMap<String, String>,
    /// Identity of the shared library. Older files have none; the next
    /// publication adds it. A device refuses to merge a file with another id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library: Option<String>,
    tables: Tables,
}
/// Absent fields read as null, so malformed rows become errors, not panics.
fn field<'a>(row: &'a Row, name: &str) -> &'a Value {
    row.get(name).unwrap_or(&Value::Null)
}
// Compare and merge a single internal schema, including when the common baseline
// or an acknowledged pending upload was written before discovery existed.
impl Snapshot {
    /// Check the envelope before migrating anything, then the full contents.
    fn checked(self, schema: &[Table]) -> Result<Self> {
        ensure!(
            self.format == "VocabularyTrainer",
            "Not a VocabularyTrainer library"
        );
        ensure!(
            (1..=10).contains(&self.version),
            "Unsupported sync format version {}",
            self.version
        );
        let snapshot = self.upgrade()?;
        validate(&snapshot, schema)?;
        Ok(snapshot)
    }
    fn upgrade(mut self) -> Result<Self> {
        if self.version == 1 {
            ensure!(
                self.tables
                    .insert("discovery_answers".into(), vec![])
                    .is_none(),
                "Unexpected V1 table"
            );
            self.version = 2;
        }
        if self.version == 2 {
            for name in REVERSE_TABLES {
                ensure!(
                    self.tables.insert(name.into(), vec![]).is_none(),
                    "Unexpected V2 table"
                );
            }
            self.version = 3;
        }
        if self.version == 3 {
            ensure!(
                self.tables.insert("fsrs_weights".into(), vec![]).is_none(),
                "Unexpected V3 table"
            );
            upgrade_schedules(&mut self.tables)?;
            self.version = 4;
        }
        if self.version == 4 {
            for row in self
                .tables
                .get_mut("study_settings")
                .context("Missing study settings")?
            {
                row.insert("daily_bonus".into(), json!(0));
                row.insert("new_bonus".into(), json!(0));
                row.insert("bonus_day".into(), json!(""));
            }
            self.version = 5;
        }
        if self.version == 5 {
            upgrade_schedules(&mut self.tables)?;
            self.version = 6;
        }
        if self.version == 6 {
            for row in self
                .tables
                .get_mut("presentation_settings")
                .context("Missing presentation settings")?
            {
                row.insert("frequency_goal".into(), json!(1000));
            }
            self.version = 7;
        }
        if self.version == 7 {
            self.version = 8;
        }
        if self.version == 8 {
            for table in ["cards", "discovery_answers"] {
                for row in self
                    .tables
                    .get_mut(table)
                    .context("Missing frequency table")?
                {
                    if let Some(word) = row.get("word").and_then(Value::as_str) {
                        let position = crate::coverage::frequency_position(word);
                        if let Some(rank) = position {
                            row.insert("rank".into(), json!(rank));
                        } else if table == "cards" {
                            row.insert("rank".into(), Value::Null);
                        }
                    }
                }
            }
            self.version = 9;
        }
        if self.version == 9 {
            for row in self
                .tables
                .get_mut("study_settings")
                .context("Missing study settings")?
            {
                row.entry("learn_ahead").or_insert(json!(0));
            }
            self.version = 10;
        }
        Ok(self)
    }
    fn publication(mut self) -> Self {
        // Older readers must not discard the Learn Ahead setting.
        self.version = 10;
        self
    }
}

/// Rebuild schedules stored by older app versions with the current model,
/// using each card's own review history from the same file. Runs once when
/// a version 3 snapshot is upgraded; version 4 rows already parse.
fn upgrade_schedules(tables: &mut Tables) -> Result<()> {
    for name in TABLES {
        ensure!(tables.contains_key(*name), "Incomplete snapshot");
    }
    let fsrs = scheduler(&[]);
    for (table, key, log, link) in [
        ("cards", "id", "reviews", "card"),
        ("reverse_study", "card", "reverse_reviews", "card"),
        ("grammar_schedule", "prompt", "grammar_reviews", "prompt"),
    ] {
        type Job = (usize, Vec<(i64, Rating, bool)>, i64);
        let mut jobs: Vec<Job> = vec![];
        for (index, row) in tables[table].iter().enumerate() {
            let fresh = row
                .get("schedule")
                .and_then(|v| v.as_str())
                .map(|s| serde_json::from_str::<Memory>(s).is_ok_and(|m| m.scheduler_version == 2))
                .unwrap_or(false);
            if fresh {
                continue;
            }
            let id = row.get(key).context("Missing snapshot key")?;
            let mut history: Vec<(i64, String, Rating, bool)> = vec![];
            for e in tables[log].iter().filter(|r| r.get(link) == Some(id)) {
                history.push((
                    field(e, "reviewed")
                        .as_i64()
                        .context("Invalid review time")?,
                    field(e, "id").as_str().unwrap_or_default().to_owned(),
                    rating(field(e, "rating"))?,
                    field(e, "log")
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .is_some_and(|details| {
                            details["scheduler_version"].as_u64().unwrap_or(0) < 2
                                && details["hint_used"] == true
                        }),
                ));
            }
            history.sort_by_key(|(reviewed, id, _, _)| (*reviewed, id.clone()));
            let timeline = history
                .into_iter()
                .map(|(reviewed, _, grade, hinted)| (reviewed, grade, hinted))
                .collect();
            let keep_due = field(row, "due").as_i64().unwrap_or(0);
            jobs.push((index, timeline, keep_due));
        }
        let rows = tables.get_mut(table).context("Incomplete snapshot")?;
        for (index, history, keep_due) in jobs {
            let row = &mut rows[index];
            let memory = if history.is_empty() {
                Memory::default()
            } else {
                let key = field(row, key).as_str().unwrap_or_default();
                rebuild_memory(&fsrs, 0.9, &history, key).0
            };
            row.insert("schedule".into(), serde_json::to_string(&memory)?.into());
            row.insert("due".into(), keep_due.into());
        }
    }
    Ok(())
}
fn uuid(db: &Connection) -> Result<String> {
    Ok(db.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?)
}

struct Table {
    name: &'static str,
    columns: Vec<(String, String, bool)>,
    key: Vec<String>,
}
impl Table {
    fn list(db: &Connection) -> Result<Vec<Self>> {
        TABLES
            .iter()
            .map(|&name| {
                let mut columns = vec![];
                let mut key = vec![];
                let mut stmt = db.prepare(&format!("PRAGMA table_info({name})"))?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let column: String = r.get(1)?;
                    let pk: u32 = r.get(5)?;
                    if pk > 0 {
                        key.push((pk, column.clone()));
                    }
                    columns.push((column, r.get(2)?, r.get::<_, bool>(3)? || pk > 0));
                }
                ensure!(!key.is_empty(), "Missing local table {name}");
                key.sort();
                Ok(Self {
                    name,
                    columns,
                    key: key.into_iter().map(|(_, k)| k).collect(),
                })
            })
            .collect()
    }
    fn id(&self, row: &Row) -> String {
        serde_json::to_string(&self.key.iter().map(|k| field(row, k)).collect::<Vec<_>>())
            .unwrap_or_default()
    }
    fn validate(&self, rows: &[Row]) -> Result<()> {
        let mut keys = HashSet::new();
        for r in rows {
            ensure!(
                r.len() == self.columns.len(),
                "Unexpected columns in {}",
                self.name
            );
            for (name, kind, required) in &self.columns {
                let v = r.get(name).context("Missing snapshot field")?;
                ensure!(
                    (!required && v.is_null())
                        || match kind.as_str() {
                            "INTEGER" => v.as_i64().is_some(),
                            "REAL" => v.is_number(),
                            "TEXT" => v.is_string(),
                            _ => false,
                        },
                    "Invalid {}.{name}",
                    self.name
                );
            }
            ensure!(keys.insert(self.id(r)), "Duplicate key in {}", self.name);
            if matches!(self.name, "reviews" | "reverse_reviews" | "grammar_reviews") {
                rating(field(r, "rating"))?;
                ensure!(
                    serde_json::from_str::<Value>(
                        field(r, "log").as_str().context("Invalid review log")?
                    )?
                    .is_object(),
                    "Invalid review log"
                );
            }
            if self.name == "discovery_answers" {
                ensure!(
                    !field(r, "word")
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .is_empty()
                        && matches!(field(r, "reverse").as_i64(), Some(0 | 1))
                        && matches!(field(r, "learn").as_i64(), Some(0 | 1))
                        && matches!(field(r, "rank").as_i64(), Some(1..=20000)),
                    "Invalid discovery decision"
                );
            }
            if self.name == "study_settings" {
                ensure!(
                    matches!(field(r, "learn_ahead").as_i64(), Some(0 | 120 | 300 | 1200)),
                    "Invalid Learn Ahead interval"
                );
            }
            if self.name == "presentation_settings" {
                ensure!(
                    matches!(
                        field(r, "frequency_goal").as_i64(),
                        Some(n) if n % 1000 == 0 && (1000..=20000).contains(&n)
                    ),
                    "Invalid frequency goal"
                );
            }
            if self.name == "reverse_study" {
                ensure!(
                    field(r, "reviews").as_i64().is_some_and(|n| n >= 0)
                        && field(r, "views").as_i64().is_some_and(|n| n >= 0),
                    "Invalid reverse counters"
                );
                if field(r, "reviews") != 0 || !field(r, "schedule").is_null() {
                    serde_json::from_str::<Memory>(
                        field(r, "schedule")
                            .as_str()
                            .context("Missing reverse schedule")?,
                    )?;
                }
            }
            if self.name == "grammar_schedule" {
                serde_json::from_str::<Memory>(
                    field(r, "schedule")
                        .as_str()
                        .context("Missing grammar schedule")?,
                )?;
            }
            if self.name == "fsrs_weights" {
                ensure!(
                    field(r, "id") == 1
                        && field(r, "params").is_string()
                        && field(r, "updated_at").as_i64().is_some()
                        && field(r, "reviews").as_i64().is_some(),
                    "Invalid weights row"
                );
                let weights: Vec<f32> =
                    serde_json::from_str(field(r, "params").as_str().unwrap_or_default())?;
                ensure!(fsrs::FSRS::new(&weights).is_ok(), "Invalid weights");
            }
        }
        Ok(())
    }
}
fn read_local(db: &Connection, schema: &[Table]) -> Result<Tables> {
    let mut data = Tables::new();
    for t in schema {
        let mut stmt = db.prepare(&format!("SELECT * FROM {} ORDER BY rowid", t.name))?;
        let rows = stmt
            .query_map([], |r| {
                let mut row = Row::new();
                for (i, (name, _, _)) in t.columns.iter().enumerate() {
                    let v = match r.get_ref(i)? {
                        ValueRef::Integer(n) => n.into(),
                        ValueRef::Real(n) => n.into(),
                        ValueRef::Text(_) => r.get::<_, String>(i)?.into(),
                        ValueRef::Null => Value::Null,
                        ValueRef::Blob(_) => return Err(rusqlite::Error::InvalidQuery),
                    };
                    row.insert(name.clone(), v);
                }
                Ok(row)
            })?
            .collect::<rusqlite::Result<_>>()?;
        data.insert(t.name.into(), rows);
    }
    Ok(data)
}
fn replace_local(db: &Connection, schema: &[Table], data: &Tables) -> Result<()> {
    // Only the whitelisted user tables, within the caller's transaction.
    for t in schema.iter().rev() {
        db.execute(&format!("DELETE FROM {}", t.name), [])?;
    }
    for t in schema {
        let columns = t.columns.iter().map(|c| c.0.as_str()).collect::<Vec<_>>();
        let marks = vec!["?"; columns.len()].join(",");
        let mut stmt = db.prepare(&format!(
            "INSERT INTO {} ({}) VALUES ({marks})",
            t.name,
            columns.join(",")
        ))?;
        for row in &data[t.name] {
            stmt.execute(params_from_iter(columns.iter().map(|&k| {
                match &row[k] {
                    Value::String(s) => Sql::Text(s.clone()),
                    Value::Number(n) => n
                        .as_i64()
                        .map(Sql::Integer)
                        .unwrap_or_else(|| Sql::Real(n.as_f64().unwrap())),
                    _ => Sql::Null,
                }
            })))?;
        }
    }
    Ok(())
}
fn default_tables(schema: &[Table]) -> Tables {
    let mut t: Tables = schema.iter().map(|t| (t.name.to_owned(), vec![])).collect();
    for (table, row) in [
        (
            "study_settings",
            json!({"id":1,"daily_limit":200,"learn_ahead":0,"new_limit":15,"recall_goal":5,"daily_bonus":0,"new_bonus":0,"bonus_day":""}),
        ),
        (
            "presentation_settings",
            json!({"id":1,"reverse":0,"frequency_goal":1000}),
        ),
    ] {
        t.get_mut(table)
            .unwrap()
            .push(row.as_object().unwrap().clone());
    }
    t
}
// V1 clients before exact JSON float parsing could store a baseline whose
// grammar difficulties differed from the wire by one or two representable values.
fn same_published_tables(old: &Tables, incoming: &Tables) -> bool {
    if old == incoming {
        return true;
    }
    if old.keys().ne(incoming.keys()) {
        return false;
    }
    old.iter().all(|(name, rows)| {
        let other = &incoming[name];
        if name != "grammar_skill" {
            return rows == other;
        }
        rows.len() == other.len()
            && rows.iter().zip(other).all(|(a, b)| {
                a.keys().eq(b.keys())
                    && a["tense"] == b["tense"]
                    && a["difficulty"]
                        .as_f64()
                        .zip(b["difficulty"].as_f64())
                        .is_some_and(|(x, y)| x.to_bits().abs_diff(y.to_bits()) <= 2)
            })
    })
}
fn validate(s: &Snapshot, schema: &[Table]) -> Result<()> {
    ensure!(
        s.format == "VocabularyTrainer" && s.version == 10,
        "Unsupported Android sync format"
    );
    ensure!(
        s.generation > 0 && !s.revision.is_empty() && s.writers.values().any(|v| v == &s.revision),
        "Invalid snapshot revision"
    );
    ensure!(s.tables.len() == schema.len(), "Incomplete snapshot");
    for t in schema {
        t.validate(s.tables.get(t.name).context("Missing snapshot table")?)?;
    }
    let cards: HashSet<_> = s.tables["cards"].iter().map(|r| &r["id"]).collect();
    for name in [
        "contexts",
        "reviews",
        "lesson_examples",
        "study_views",
        "round_plan",
        "reverse_study",
        "reverse_reviews",
        "reverse_round_plan",
    ] {
        ensure!(
            s.tables[name].iter().all(|r| cards.contains(&r["card"])),
            "Orphan card reference in {name}"
        );
    }
    let reverse_cards: HashSet<_> = s.tables["reverse_study"]
        .iter()
        .map(|r| &r["card"])
        .collect();
    ensure!(
        s.tables["reverse_reviews"]
            .iter()
            .all(|r| reverse_cards.contains(&r["card"])),
        "Reverse review without schedule"
    );
    let prompts: HashSet<_> = s.tables["grammar_practice"]
        .iter()
        .map(|r| &r["prompt"])
        .collect();
    for name in ["grammar_reviews", "grammar_schedule"] {
        ensure!(
            s.tables[name]
                .iter()
                .all(|r| prompts.contains(&r["prompt"])),
            "Orphan situation in {name}"
        );
    }
    for name in ["study_settings", "presentation_settings"] {
        ensure!(
            s.tables[name].len() == 1 && s.tables[name][0]["id"] == 1,
            "Invalid {name}"
        );
    }
    Ok(())
}
fn rating(v: &Value) -> Result<Rating> {
    rating_label(v.as_str().context("Invalid review rating")?)
}

// A word independently added on two devices is still one card. Keep the
// server's ID and translate every reference before comparing the rows.
fn align_cards(data: &mut Tables, remote: &Tables) {
    let ids: HashMap<_, _> = remote["cards"]
        .iter()
        .map(|r| ((r["word"].as_str(), r["meaning"].as_str()), &r["id"]))
        .collect();
    let mut aliases = HashMap::new();
    for c in data.get_mut("cards").unwrap() {
        if let Some(&id) = ids.get(&(c["word"].as_str(), c["meaning"].as_str()))
            && c["id"] != *id
        {
            aliases.insert(c["id"].as_str().unwrap().to_owned(), id);
            c["id"] = id.clone();
        }
    }
    for name in [
        "reviews",
        "contexts",
        "lesson_examples",
        "study_views",
        "round_plan",
        "reverse_study",
        "reverse_reviews",
        "reverse_round_plan",
    ] {
        for r in data.get_mut(name).unwrap() {
            if let Some(&id) = r["card"].as_str().and_then(|k| aliases.get(k)) {
                r["card"] = id.clone();
            }
        }
    }
}

/// The training sample size of a weights row, then its time as a tiebreak.
/// Device clocks can drift, so the time alone must not decide.
fn weights_rank(row: &Row) -> (i64, i64) {
    (
        field(row, "reviews").as_i64().unwrap_or(0),
        field(row, "updated_at").as_i64().unwrap_or(0),
    )
}
/// `recover` merges with a share that went back in time: there is no trusted
/// common baseline, so counters take the larger side instead of adding up.
fn merge_rows(
    t: &Table,
    base: &[Row],
    local: &[Row],
    remote: &[Row],
    recover: bool,
) -> Result<Vec<Row>> {
    let base: HashMap<_, _> = base.iter().map(|r| (t.id(r), r)).collect();
    let mut rows = remote.to_vec();
    let index: HashMap<_, _> = rows.iter().enumerate().map(|(i, r)| (t.id(r), i)).collect();
    for l in local {
        let key = t.id(l);
        let Some(&i) = index.get(&key) else {
            rows.push(l.clone());
            continue;
        };
        let r = &mut rows[i];
        let b = base.get(&key).copied();
        if matches!(t.name, "reviews" | "reverse_reviews" | "grammar_reviews") {
            ensure!(r == l, "Conflicting review ID {key}");
            continue;
        }
        if t.name == "fsrs_weights" {
            // The model trained on more reviews wins as a whole row on both
            // sides, so the devices converge on one shared model. Equal
            // samples fall back to the newer optimization, then the server.
            if weights_rank(l) > weights_rank(r) {
                *r = l.clone();
            }
            continue;
        }
        // Keep a prompt and its translation/credit from the same editor.
        let prompt_changed = t.name == "cards"
            && ["en", "ru", "credit"]
                .iter()
                .any(|&c| b.map(|x| field(x, c)) != Some(field(l, c)));
        let number = |v: &Value| {
            v.as_i64()
                .with_context(|| format!("Invalid number in {}", t.name))
        };
        for (c, _, _) in &t.columns {
            let before = b.map(|b| field(b, c));
            let lv = field(l, c);
            let rv = field(r, c);
            let merged = match (t.name, c.as_str()) {
                // A one-sided change wins, so a corrected answer ("I know it"
                // after "Learn") syncs; answers given on both devices keep learn.
                ("discovery_answers", "learn") => {
                    let (a, z) = (number(lv)?, number(rv)?);
                    match before.and_then(Value::as_i64) {
                        Some(old) if old == z => a,
                        Some(old) if old == a => z,
                        _ => a.max(z),
                    }
                    .into()
                }
                ("discovery_answers", "checked_at") => number(lv)?.min(number(rv)?).into(),
                ("study_views", "total")
                | ("reverse_study", "views")
                | ("grammar_practice", "attempts") => {
                    let a = number(lv)?;
                    let z = number(rv)?;
                    if recover {
                        a.max(z).into()
                    } else {
                        let old = before.and_then(Value::as_i64).unwrap_or(0);
                        ensure!(a >= old && z >= old, "Invalid counter in {}", t.name);
                        (z.checked_add(a - old).context("Counter overflow")?).into()
                    }
                }
                ("grammar_practice", "last_seen") => number(lv)?.max(number(rv)?).into(),
                ("cards", "en" | "ru" | "credit") if prompt_changed => lv.clone(),
                _ if before != Some(lv) => lv.clone(),
                _ => continue,
            };
            r.insert(c.clone(), merged);
        }
    }
    Ok(rows)
}
fn events<'a>(data: &'a Tables, table: &str, key: &str, id: &Value) -> Vec<&'a Row> {
    data[table].iter().filter(|r| &r[key] == id).collect()
}
fn merge(
    base: &Tables,
    mut local: Tables,
    remote: &Tables,
    schema: &[Table],
    recover: bool,
) -> Result<Tables> {
    let mut base = base.clone();
    align_cards(&mut local, remote);
    align_cards(&mut base, remote);
    let mut out = Tables::new();
    for t in schema {
        out.insert(
            t.name.to_owned(),
            merge_rows(t, &base[t.name], &local[t.name], &remote[t.name], recover)?,
        );
    }
    // Only replay timelines that actually forked. A normal handoff copies the
    // exact scheduling state. The stepping below is shared with grading, so
    // both devices converge on the same merged timeline.
    //
    // Personalized weights travel in fsrs_weights and are already merged at
    // this point, so a fork replays under one shared model on every device.
    let weights: Vec<f32> = out
        .get("fsrs_weights")
        .and_then(|rows| rows.first())
        .and_then(|r| r["params"].as_str())
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let fsrs = scheduler(&weights);
    for (table, key, log, link) in [
        ("cards", "id", "reviews", "card"),
        ("reverse_study", "card", "reverse_reviews", "card"),
        ("grammar_schedule", "prompt", "grammar_reviews", "prompt"),
    ] {
        let mut rows = out.remove(table).unwrap();
        let known: HashSet<_> = base[log].iter().map(|r| &r["id"]).collect();
        let mut added_local = HashSet::new();
        let mut added_remote = HashSet::new();
        for (side, added) in [(&local, &mut added_local), (remote, &mut added_remote)] {
            for r in &side[log] {
                if !known.contains(&r["id"]) {
                    added.insert(&r[link]);
                }
            }
        }
        for row in &mut rows {
            let id: Value = row[key].clone();
            if !added_local.contains(&id) && added_remote.contains(&id) {
                let newer = remote[table]
                    .iter()
                    .find(|r| r[key] == id)
                    .context("Review without schedule")?;
                for c in ["schedule", "due", "reviews"] {
                    if let Some(v) = newer.get(c) {
                        row[c] = v.clone();
                    }
                }
                continue;
            }
            if !added_local.contains(&id) || !added_remote.contains(&id) {
                continue;
            }
            let prior = base[table].iter().find(|r| r[key] == id);
            let state = prior
                .and_then(|r| r["schedule"].as_str())
                .and_then(|s| serde_json::from_str::<Memory>(s).ok());
            let replay_all = state.is_none();
            let mut memory = state;
            let mut timeline = events(&out, log, link, &id);
            if !replay_all {
                timeline.retain(|r| !known.contains(&r["id"]));
            }
            timeline.sort_by_key(|r| {
                let details: Value =
                    serde_json::from_str(r["log"].as_str().unwrap_or("{}")).unwrap_or_default();
                (
                    r["reviewed"].as_i64(),
                    details["reviewed_ms"]
                        .as_i64()
                        .unwrap_or(r["reviewed"].as_i64().unwrap_or(0) * 1000),
                    r["id"].as_str(),
                )
            });
            let priority = if table == "reverse_study" {
                out["cards"]
                    .iter()
                    .find(|r| r["id"] == id)
                    .and_then(|r| r.get("priority"))
            } else {
                row.get("priority")
            };
            let _ = priority;
            let retention = 0.9;
            let base_reviews = if replay_all {
                0
            } else {
                prior.and_then(|r| r["reviews"].as_i64()).unwrap_or(0)
            };
            let mut due = prior.and_then(|r| r["due"].as_i64()).unwrap_or(0);
            let id_str = id.as_str().unwrap_or_default();
            for r in timeline {
                let reviewed = r["reviewed"].as_i64().context("Invalid review time")?;
                let at =
                    chrono::DateTime::from_timestamp(reviewed, 0).context("Invalid review time")?;
                let details: Value =
                    serde_json::from_str(r["log"].as_str().context("Invalid log")?)?;
                let mut grade = rating(&r["rating"])?;
                if details["scheduler_version"].as_u64().unwrap_or(0) < 2
                    && details["hint_used"] == true
                    && grade != Rating::Again
                {
                    grade = Rating::Hard;
                }
                let seed = format!("{id_str}:{reviewed}:{grade:?}");
                let (next, next_due, _) = schedule_review(
                    &fsrs,
                    memory,
                    at,
                    grade,
                    details["hint_used"] == true,
                    retention,
                    &seed,
                )?;
                memory = Some(next);
                due = next_due;
            }
            row["schedule"] = serde_json::to_string(&memory.unwrap_or_default())?.into();
            row["due"] = due.into();
            if matches!(table, "cards" | "reverse_study") {
                row["reviews"] = (base_reviews
                    + events(&out, log, link, &id)
                        .iter()
                        .filter(|r| !known.contains(&r["id"]))
                        .count() as i64)
                    .into();
            }
        }
        out.insert(table.into(), rows);
    }
    let prior_ids: HashSet<_> = base["grammar_reviews"].iter().map(|r| &r["id"]).collect();
    let mut signals = vec![];
    for r in &out["grammar_reviews"] {
        if prior_ids.contains(&r["id"]) {
            continue;
        }
        let details: Value = serde_json::from_str(r["log"].as_str().context("Invalid log")?)?;
        if let (Some(topic), Some(signal)) =
            (details["topic"].as_str(), details["skill_signal"].as_f64())
        {
            signals.push((
                r["reviewed"].as_i64(),
                r["id"].as_str().unwrap().to_owned(),
                topic.to_owned(),
                signal,
            ));
        }
    }
    signals.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    for r in out.get_mut("grammar_skill").unwrap() {
        let same = |s: &&Row| s["tense"] == r["tense"];
        let old = base["grammar_skill"].iter().find(same);
        if [&local, remote]
            .iter()
            .all(|s| s["grammar_skill"].iter().find(same) != old)
        {
            let mut skill = old.and_then(|r| r["difficulty"].as_f64()).unwrap_or(0.35);
            let mut updated = false;
            for (_, _, topic, signal) in &signals {
                if r["tense"] == topic.as_str() {
                    skill = 0.75 * skill + 0.25 * signal;
                    updated = true;
                }
            }
            if updated {
                r["difficulty"] = skill.into();
            }
        }
    }
    Ok(out)
}

trait Store {
    fn read(&self) -> Result<Option<Snapshot>>;
    fn publish(&self, s: &Snapshot) -> Result<bool>;
}

/// The SMB share that holds the exchange file. Configured on each device and
/// kept next to its database, never inside the exchange file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    host: String,
    name: String,
}
/// The address used before it became configurable. Only an installation that
/// already synced with it keeps it after the upgrade.
const LEGACY_SHARE: &str = "192.168.31.44/share";
const SHARE_FILE: &str = "sync-share.txt";
impl Share {
    /// Accepts `//host/share`, `\\host\share`, `smb://host/share` or
    /// `host/share`. An empty address turns sync off.
    pub fn parse(text: &str) -> Result<Option<Self>> {
        let text = text.trim();
        let text = text.strip_prefix("smb:").unwrap_or(text).replace('\\', "/");
        let text = text.trim_matches('/');
        if text.is_empty() {
            return Ok(None);
        }
        let (host, name) = text
            .split_once('/')
            .context("Enter the share address as //server/share")?;
        ensure!(
            !host.is_empty()
                && host.len() <= 253
                && !host.starts_with('-')
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
            "Invalid server name in the share address"
        );
        ensure!(
            !name.is_empty()
                && name.len() <= 80
                && !name.starts_with('-')
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || " ._$-".contains(c)),
            "Invalid share name (folders inside the share are not supported)"
        );
        Ok(Some(Self {
            host: host.into(),
            name: name.into(),
        }))
    }
}
impl std::fmt::Display for Share {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "//{}/{}", self.host, self.name)
    }
}
/// Evidence that this installation synced before the address became a setting.
fn synced_before(root: &Path) -> Result<bool> {
    let path = root.join("trainer.sqlite3");
    if !path.exists() {
        return Ok(false);
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(3))?;
    let table: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='android_sync')",
        [],
        |r| r.get(0),
    )?;
    Ok(table
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM android_sync WHERE base IS NOT NULL OR pending IS NOT NULL)",
            [],
            |r| r.get(0),
        )?)
}
/// The configured share of this device, or None when sync is off.
/// `VT_SYNC_SHARE` overrides the setting for a single run.
pub fn share(root: &Path) -> Result<Option<Share>> {
    if let Some(value) = std::env::var_os("VT_SYNC_SHARE") {
        return Share::parse(value.to_str().context("Invalid VT_SYNC_SHARE")?);
    }
    let path = root.join(SHARE_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // One-time upgrade: keep the old address only where it was used.
            let text = if synced_before(root)? {
                LEGACY_SHARE
            } else {
                ""
            };
            std::fs::create_dir_all(root)?;
            std::fs::write(&path, format!("{text}\n"))?;
            text.into()
        }
        Err(e) => return Err(e.into()),
    };
    let configured = Share::parse(&text)?;
    // Disposable end-to-end runs in a fresh data directory keep working; they
    // only ever touch a vt-sync-test-* folder.
    if configured.is_none() && std::env::var_os("VT_SYNC_TEST_FOLDER").is_some() {
        return Share::parse(LEGACY_SHARE);
    }
    Ok(configured)
}
/// Store the address typed in Settings. An empty text turns sync off.
pub fn set_share(root: &Path, text: &str) -> Result<Option<Share>> {
    let share = Share::parse(text)?;
    std::fs::create_dir_all(root)?;
    let tmp = root.join("sync-share.tmp");
    let line = share
        .as_ref()
        .map(|s| format!("{}/{}\n", s.host, s.name))
        .unwrap_or_else(|| "\n".into());
    std::fs::write(&tmp, line)?;
    std::fs::rename(tmp, root.join(SHARE_FILE))?;
    Ok(share)
}

struct Smb<'a> {
    #[cfg_attr(target_os = "android", allow(dead_code))]
    share: &'a Share,
    folder: &'a str,
}
#[cfg(not(target_os = "android"))]
impl Smb<'_> {
    fn command(&self, op: &str) -> Command {
        let mut c = Command::new("timeout");
        c.args([
            "--kill-after=2",
            "18",
            "/usr/bin/python3",
            "-I",
            "-c",
            include_str!("../assets/sync-smb.py"),
            op,
            &self.share.host,
            &self.share.name,
            self.folder,
        ]);
        c
    }
}
#[cfg(target_os = "android")]
impl Store for Smb<'_> {
    fn read(&self) -> Result<Option<Snapshot>> {
        crate::mobile::read(self.folder)?
            .map(|bytes| serde_json::from_slice(&bytes).context("Unreadable library.json"))
            .transpose()
    }
    fn publish(&self, snapshot: &Snapshot) -> Result<bool> {
        crate::mobile::publish(self.folder, &serde_json::to_vec(snapshot)?)
    }
}
#[cfg(not(target_os = "android"))]
impl Store for Smb<'_> {
    fn read(&self) -> Result<Option<Snapshot>> {
        let out = self.command("read").output()?;
        if out.status.code() == Some(3) {
            return Ok(None);
        }
        ensure!(
            out.status.success(),
            "SMB read failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(Some(
            serde_json::from_slice(&out.stdout).context("Unreadable library.json")?,
        ))
    }
    fn publish(&self, s: &Snapshot) -> Result<bool> {
        let mut child = self
            .command("publish")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let data = serde_json::to_vec(s)?;
        let written = child
            .stdin
            .take()
            .context("SMB helper stdin")?
            .write_all(&data);
        let out = child.wait_with_output()?;
        if out.status.code() == Some(4) {
            return Ok(false);
        }
        ensure!(
            out.status.success(),
            "SMB upload failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
        written?;
        Ok(true)
    }
}

const COUNTERS: [(&str, &str); 3] = [
    ("study_views", "total"),
    ("reverse_study", "views"),
    ("grammar_practice", "attempts"),
];
/// Whether the share went back in time relative to the last agreed snapshot:
/// the file is gone, older, rewritten under the same revision, lost records
/// or counters. Such a share cannot serve as a three-way merge baseline.
fn regressed(previous: &Snapshot, incoming: Option<&Snapshot>, schema: &[Table]) -> bool {
    let Some(incoming) = incoming else {
        return true;
    };
    if incoming.generation < previous.generation
        || (incoming.generation == previous.generation && incoming.revision != previous.revision)
    {
        return true;
    }
    if incoming.revision == previous.revision {
        return !same_published_tables(&previous.tables, &incoming.tables);
    }
    let mut prior = previous.tables.clone();
    align_cards(&mut prior, &incoming.tables);
    schema.iter().any(|t| {
        let rows: HashMap<_, _> = incoming.tables[t.name]
            .iter()
            .map(|r| (t.id(r), r))
            .collect();
        prior[t.name].iter().any(|row| {
            let Some(now) = rows.get(&t.id(row)) else {
                return true;
            };
            COUNTERS
                .iter()
                .filter(|(table, _)| *table == t.name)
                .any(|(_, c)| field(now, c).as_i64() < field(row, c).as_i64())
        })
    })
}

/// Device-private sync state and the local library, read in one transaction.
struct State {
    device: String,
    base: Option<String>,
    pending: Option<String>,
    library: Option<String>,
    local: Tables,
}
/// What one round writes locally before it publishes.
struct Plan {
    merged: Option<Tables>,
    base: Option<String>,
    pending: Option<Snapshot>,
    library: Option<String>,
}
fn read_state(db: &Connection, schema: &[Table]) -> Result<State> {
    let (device, base, pending, library) = db.query_row(
        "SELECT device,base,pending,library FROM android_sync WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    Ok(State {
        device,
        base,
        pending,
        library,
        local: read_local(db, schema)?,
    })
}
fn data_version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA data_version", [], |r| r.get(0))?)
}
/// Merge the downloaded snapshot into the local state. Touches the database
/// only for random IDs, so it runs without holding the write lock.
fn prepare(
    db: &Connection,
    schema: &[Table],
    state: State,
    remote: Option<&Snapshot>,
    force: bool,
) -> Result<Option<Plan>> {
    let State {
        device,
        base,
        pending,
        library,
        local: stored,
    } = state;
    let parse = |text: &str| {
        serde_json::from_str::<Snapshot>(text)
            .map_err(anyhow::Error::from)
            .and_then(|s| s.checked(schema))
    };
    // A baseline this version cannot read is no baseline: fall back to the
    // recovery merge instead of failing on every sync.
    let mut recovering = false;
    let mut base = match base.as_deref().map(parse).transpose() {
        Ok(base) => base,
        Err(_) => {
            recovering = true;
            None
        }
    };
    // A disconnect after the rename can lose its reply. Later writers
    // carry our acknowledgement forward, even after several more syncs.
    let had_pending = pending.is_some();
    if let Some(p) = pending.as_deref().and_then(|p| parse(p).ok())
        && remote.and_then(|r| r.writers.get(&device)) == Some(&p.revision)
    {
        base = Some(p);
    }
    let mut library = library.or_else(|| base.as_ref().and_then(|b| b.library.clone()));
    let remote_library = remote.and_then(|r| r.library.as_ref());
    if let (Some(mine), Some(theirs)) = (&library, remote_library)
        && mine != theirs
    {
        // An older client drops the id when it republishes, and the next
        // device then mints a new one. A file that still continues this
        // device's history is the same library under its new id.
        let continues = base.as_ref().zip(remote).is_some_and(|(b, r)| {
            r.generation > b.generation && b.writers.keys().all(|k| r.writers.contains_key(k))
        });
        ensure!(
            continues,
            "The share holds a different library ({theirs}); this device belongs to library {mine}. Nothing was merged. Check the sync address in Settings."
        );
        library = Some(theirs.clone());
    }
    let ours = library.is_some() && library.as_ref() == remote_library;
    let mut local = stored.clone();
    let mut carried_writers = BTreeMap::new();
    let mut floor_generation = 0;
    if let Some(previous) = &base {
        let same_history = remote.is_none_or(|incoming| {
            previous
                .writers
                .keys()
                .all(|k| incoming.writers.contains_key(k))
        });
        ensure!(
            ours || same_history,
            "Server library belongs to a different sync history"
        );
        if !same_history || regressed(previous, remote, schema) {
            // An empty share may also be a stranger's share at the same
            // address, so only an explicit sync republishes the library there.
            ensure!(
                remote.is_some() || force,
                "The library file is missing on the share. Use the Sync command in the menu to publish this device's library there again."
            );
            // Keep everything agreed before, then merge with the share as a
            // fork without a common baseline. Nothing is dropped.
            local = merge(&previous.tables, local, &previous.tables, schema, true)?;
            carried_writers = previous.writers.clone();
            floor_generation = previous.generation;
            recovering = true;
            base = None;
        }
    }
    let same_base = base
        .as_ref()
        .zip(remote)
        .is_some_and(|(b, r)| b.revision == r.revision && b.tables == r.tables);
    let bound = remote_library.is_none() || ours;
    if !had_pending
        && !recovering
        && bound
        && same_base
        && remote.is_some_and(|r| local == r.tables)
    {
        return Ok(None);
    }
    let defaults = default_tables(schema);
    // A new phone can be the first device to run. Leave an empty share
    // available for the first device that actually has data to publish.
    if remote.is_none() && local == defaults {
        return Ok(None);
    }
    let merged = match remote {
        None => local,
        Some(r) if same_base || local == r.tables => local,
        Some(r) if local == defaults || base.as_ref().is_some_and(|b| b.tables == local) => {
            r.tables.clone()
        }
        Some(r) => merge(
            base.as_ref().map(|s| &s.tables).unwrap_or(&defaults),
            local,
            &r.tables,
            schema,
            recovering,
        )?,
    };
    if merged != stored {
        for t in schema {
            t.validate(&merged[t.name])?;
        }
    }
    let pending = if recovering || remote.is_none_or(|r| r.tables != merged) {
        let revision = uuid(db)?;
        let mut writers = remote.map(|r| r.writers.clone()).unwrap_or_default();
        for (writer, revision) in carried_writers {
            writers.entry(writer).or_insert(revision);
        }
        writers.insert(device.clone(), revision.clone());
        let library = match remote_library.or(library.as_ref()) {
            Some(id) => id.clone(),
            None => uuid(db)?,
        };
        let snapshot = Snapshot {
            format: "VocabularyTrainer".into(),
            version: 10,
            generation: remote.map_or(0, |r| r.generation).max(floor_generation) + 1,
            revision,
            parent: remote.map(|r| r.revision.clone()),
            writers,
            library: Some(library),
            tables: merged.clone(),
        };
        validate(&snapshot, schema)?;
        Some(snapshot.publication())
    } else {
        None
    };
    Ok(Some(Plan {
        merged: (merged != stored).then_some(merged),
        base: remote.map(serde_json::to_string).transpose()?,
        pending,
        library: remote_library.cloned(),
    }))
}
fn apply(db: &Connection, schema: &[Table], plan: &Plan) -> Result<()> {
    // Invalidate undo atomically with the snapshot. A grade may have been
    // recorded while the worker was downloading the remote library.
    db.execute("DELETE FROM last_grade_undo", [])?;
    if let Some(merged) = &plan.merged {
        replace_local(db, schema, merged)?;
    }
    db.execute(
        "UPDATE android_sync SET base=?,pending=?,library=COALESCE(?,library) WHERE id=1",
        params![
            plan.base,
            plan.pending
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            plan.library
        ],
    )?;
    Ok(())
}

#[cfg(test)]
fn sync_db(db: &mut Connection, store: &impl Store) -> Result<bool> {
    sync_db_with(db, store, false)
}
/// `force` comes from an explicit user action and allows republishing the
/// library to a share that lost its file.
fn sync_db_with(db: &mut Connection, store: &impl Store, force: bool) -> Result<bool> {
    db.execute_batch(
        "PRAGMA foreign_keys=ON; CREATE TABLE IF NOT EXISTS android_sync(
        id INTEGER PRIMARY KEY CHECK(id=1), device TEXT NOT NULL, base TEXT, pending TEXT);
        INSERT OR IGNORE INTO android_sync(id,device) VALUES(1,lower(hex(randomblob(16))));",
    )?;
    let bound: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('android_sync') WHERE name='library')",
        [],
        |r| r.get(0),
    )?;
    if !bound {
        db.execute_batch("ALTER TABLE android_sync ADD COLUMN library TEXT")?;
    }
    let schema = Table::list(db)?;
    let mut changed = false;
    for _ in 0..4 {
        // Download and check everything before touching the database.
        let remote = store
            .read()?
            .map(|s| s.checked(&schema))
            .transpose()
            .context("Invalid library.json on the share; local library retained")?;
        let mut attempt = 0;
        let plan = loop {
            if attempt >= 2 {
                // The library keeps changing under us: merge under the lock.
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let state = read_state(&tx, &schema)?;
                let Some(plan) = prepare(&tx, &schema, state, remote.as_ref(), force)? else {
                    return Ok(changed);
                };
                apply(&tx, &schema, &plan)?;
                tx.commit()?;
                break plan;
            }
            // Merge without the write lock so grading is never blocked by a
            // replay; write only if nothing changed in the meantime.
            let tx = db.transaction()?;
            let seen = data_version(&tx)?;
            let state = read_state(&tx, &schema)?;
            tx.commit()?;
            let Some(plan) = prepare(db, &schema, state, remote.as_ref(), force)? else {
                return Ok(changed);
            };
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if data_version(&tx)? != seen {
                attempt += 1;
                continue;
            }
            apply(&tx, &schema, &plan)?;
            tx.commit()?;
            break plan;
        };
        changed |= plan.merged.is_some();
        let Some(p) = plan.pending else {
            return Ok(changed);
        };
        if store.publish(&p)? {
            db.execute(
                "UPDATE android_sync SET base=pending,pending=NULL,library=? WHERE id=1",
                [&p.library],
            )?;
            return Ok(changed);
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    bail!("Another device is syncing. Try again shortly.")
}

/// Sync the library in `root` with the configured share. `force` marks an
/// explicit user request (see `sync_db_with`).
pub fn run(root: &Path, folder: &str, force: bool) -> Result<bool> {
    let share = share(root)?.context("Sync is off: enter the share address in Settings")?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("android-sync.lock"))?;
    lock.try_lock().context("Another local sync is running")?;
    let mut db = Connection::open_with_flags(
        root.join("trainer.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    db.busy_timeout(Duration::from_secs(3))?;
    crate::library::migrate_word_goal(&db)?;
    let store = Smb {
        share: &share,
        folder,
    };
    sync_db_with(&mut db, &store, force).with_context(|| share.to_string())
}

pub fn folder() -> Result<String> {
    if let Some(folder) = std::env::var_os("VT_SYNC_TEST_FOLDER") {
        let s = folder.to_str().context("Invalid test folder")?;
        ensure!(
            s.starts_with("vt-sync-test-")
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid test folder"
        );
        return Ok(s.into());
    }
    #[cfg(target_os = "android")]
    return crate::mobile::folder();
    #[cfg(not(target_os = "android"))]
    Ok("VocabularyTrainer".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Entry, Library, Rating};
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Server {
        file: RefCell<Option<Snapshot>>,
        lose_reply: Cell<bool>,
    }
    impl Store for Server {
        fn read(&self) -> Result<Option<Snapshot>> {
            Ok(self.file.borrow().clone())
        }
        fn publish(&self, s: &Snapshot) -> Result<bool> {
            if self.file.borrow().as_ref().map(|s| &s.revision) != s.parent.as_ref() {
                return Ok(false);
            }
            *self.file.borrow_mut() = Some(serde_json::from_slice(&serde_json::to_vec(s)?)?);
            if self.lose_reply.replace(false) {
                bail!("Lost SMB reply");
            }
            Ok(true)
        }
    }

    #[test]
    fn synced_word_pair_can_be_repaired_and_shared_without_losing_history() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vt-sync-repair-{}",
            uuid(&Connection::open_in_memory()?)?
        ));
        let mut pc = Library::open(&root.join("pc"))?;
        let mut phone = Library::open(&root.join("phone"))?;
        pc.save(&Entry {
            word: "means".into(),
            meaning: "способ".into(),
            en: "means".into(),
            ru: "способ".into(),
            ..Default::default()
        })?;
        let before = pc.rows()?.remove(0);
        let server = Server::default();
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        phone.refresh_dictionary()?;
        let repaired = phone.rows()?.remove(0);
        assert_eq!(repaired.en, "Email is a convenient means of communication.");
        sync_db(&mut phone.db, &server)?;
        sync_db(&mut pc.db, &server)?;
        let merged = pc.rows()?.remove(0);
        assert_eq!(
            (&merged.id, merged.due, merged.reviews),
            (&before.id, before.due, before.reviews)
        );
        assert_eq!(merged.en, repaired.en);
        drop((pc, phone));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn authored_examples_and_extended_ranks_reach_another_device() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vt-sync-10k-{}",
            uuid(&Connection::open_in_memory()?)?
        ));
        let mut pc = Library::open(&root.join("pc"))?;
        let mut phone = Library::open(&root.join("phone"))?;
        let e = Entry {
            word: "know".into(),
            meaning: "знать".into(),
            pos: "verb".into(),
            en: "I know where the spare key is.".into(),
            ru: "Я знаю, где лежит запасной ключ.".into(),
            credit: "VocabularyTrainer · authored example".into(),
            rank: Some(10451),
            examples: vec![(
                "Do you know the name of this song?".into(),
                "Ты знаешь название этой песни?".into(),
                "VocabularyTrainer · authored example".into(),
            )],
            ..Default::default()
        };
        crate::discovery::record(&pc, &e, false, true)?;
        let server = Server::default();
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        let rank: i64 = phone.db.query_row(
            "SELECT rank FROM discovery_answers WHERE word='know'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(rank, 10451);
        let example: String = phone
            .db
            .query_row("SELECT en FROM lesson_examples", [], |r| r.get(0))?;
        assert_eq!(example, "Do you know the name of this song?");
        drop((pc, phone));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn independent_word_directions_survive_offline_merges() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vt-directions-{}",
            uuid(&Connection::open_in_memory()?)?
        ));
        let mut pc = Library::open(&root.join("pc"))?;
        let mut phone = Library::open(&root.join("phone"))?;
        let server = Server::default();
        pc.save(&Entry {
            word: "know".into(),
            meaning: "знать".into(),
            en: "I know you.".into(),
            ru: "Я тебя знаю.".into(),
            ..Default::default()
        })?;
        pc.db
            .execute("UPDATE study_settings SET new_limit=1,daily_limit=3", [])?;
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        let forward = pc.rows()?.remove(0);
        pc.record_view(&forward.id, false)?;
        pc.grade(&forward, Rating::Easy, false)?;
        let expected = pc.rows()?.remove(0);
        phone
            .db
            .execute("UPDATE presentation_settings SET reverse=1", [])?;
        let unseen = phone.rows()?.remove(0);
        assert!(unseen.reverse && unseen.reviews == 0);
        phone.record_view(&unseen.id, true)?;
        phone.grade(&unseen, Rating::Again, true)?;
        let reverse = phone.rows()?.remove(0);
        assert!(phone.can_undo_grade()?);
        sync_db(&mut phone.db, &server)?;
        assert!(!phone.can_undo_grade()?);
        sync_db(&mut pc.db, &server)?;
        assert!(!pc.can_undo_grade()?);
        sync_db(&mut phone.db, &server)?;
        assert_eq!(server.read()?.unwrap().version, 10);
        let merged = pc.rows()?.remove(0);
        assert_eq!(
            (merged.reviews, merged.views, merged.due, merged.last_failed),
            (1, 1, reverse.due, true)
        );
        assert_eq!(
            (merged.other_reviews, merged.other_due),
            (1, Some(expected.due))
        );
        // Again is a free same-day retry, so only the forward Easy spends
        // the daily budget here.
        assert_eq!(pc.daily_progress()?, (3, 2));
        assert_eq!(pc.new_progress()?, (1, 2));
        // Concurrent reverse ratings replay just that timeline.
        pc.grade(&merged, Rating::Good, false)?;
        phone.grade(&phone.rows()?.remove(0), Rating::Hard, true)?;
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        sync_db(&mut pc.db, &server)?;
        let row = pc.rows()?.remove(0);
        assert_eq!(
            (row.reviews, row.other_reviews, row.other_due),
            (3, 1, Some(expected.due))
        );
        assert_eq!(pc.daily_progress()?, (3, 4));
        assert_eq!(pc.review_budget()?.1, 2);
        let mut clean = Library::open(&root.join("clean"))?;
        sync_db(&mut clean.db, &server)?;
        let schema = Table::list(&pc.db)?;
        assert_eq!(
            read_local(&clean.db, &schema)?,
            read_local(&pc.db, &schema)?
        );
        clean
            .db
            .execute("UPDATE presentation_settings SET reverse=0", [])?;
        let old = clean.rows()?.remove(0);
        assert_eq!(
            (old.reviews, old.views, old.due, old.last_failed),
            (1, 1, expected.due, false)
        );
        assert_eq!(old.other_due, Some(row.due));
        drop((pc, phone, clean));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn version_three_snapshot_upgrades_schedules_to_version_four() -> Result<()> {
        let mut tables: Tables = TABLES
            .iter()
            .filter(|&&n| n != "fsrs_weights")
            .map(|&n| (n.to_owned(), vec![]))
            .collect();
        tables.get_mut("cards").unwrap().push(
            [
                ("id".to_owned(), json!("card-1")),
                ("word".to_owned(), json!("try")),
                ("meaning".to_owned(), json!("пытаться")),
                ("schedule".to_owned(), json!("{}")),
                ("due".to_owned(), json!(1700000000)),
                ("reviews".to_owned(), json!(1)),
                ("priority".to_owned(), json!(0)),
            ]
            .into_iter()
            .collect(),
        );
        tables.get_mut("reviews").unwrap().push(
            [
                ("id".to_owned(), json!("review-1")),
                ("card".to_owned(), json!("card-1")),
                ("rating".to_owned(), json!("Good")),
                ("reviewed".to_owned(), json!(1700000000)),
                ("due".to_owned(), json!(1700000000)),
                ("log".to_owned(), json!("{\"hint_used\":false}")),
            ]
            .into_iter()
            .collect(),
        );
        let snapshot = Snapshot {
            format: "VocabularyTrainer".into(),
            version: 3,
            generation: 1,
            revision: "rev".into(),
            parent: None,
            writers: [("device".to_owned(), "rev".to_owned())]
                .into_iter()
                .collect(),
            library: None,
            tables,
        };
        let upgraded = snapshot.upgrade()?;
        assert_eq!(upgraded.version, 10);
        assert!(upgraded.tables["fsrs_weights"].is_empty());
        let schedule = upgraded.tables["cards"][0]["schedule"]
            .as_str()
            .context("Missing schedule")?;
        let memory: crate::library::Memory = serde_json::from_str(schedule)?;
        assert!(memory.last_review.is_some());
        assert_eq!(
            upgraded.tables["cards"][0]["due"].as_i64(),
            Some(1700000000)
        );
        Ok(())
    }
    #[test]
    fn word_coverage_and_missing_definitions_survive_sync() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vt-coverage-sync-{}",
            uuid(&Connection::open_in_memory()?)?
        ));
        let mut pc = crate::library::Library::open(&root.join("pc"))?;
        let mut phone = crate::library::Library::open(&root.join("phone"))?;
        let e = crate::library::Entry {
            word: "you".into(),
            rank: Some(1),
            ..Default::default()
        };
        crate::discovery::record(&pc, &e, false, true)?;
        let server = Server::default();
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        let before = crate::coverage::Profile::load(&phone.db, chrono::Utc::now())?;
        assert_eq!((before.total.queued, before.total.needs_meaning), (1, 1));
        let mut complete = e.clone();
        complete.meaning = "ты, вы".into();
        complete.en = "you".into();
        complete.ru = complete.meaning.clone();
        crate::discovery::record(&phone, &complete, false, true)?;
        sync_db(&mut phone.db, &server)?;
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        let a = crate::coverage::Profile::load(&pc.db, chrono::Utc::now())?;
        let b = crate::coverage::Profile::load(&phone.db, chrono::Utc::now())?;
        assert_eq!(
            (a.total.queued, a.total.needs_meaning, a.total.covered()),
            (1, 0, 1)
        );
        assert_eq!(
            (b.total.queued, b.total.needs_meaning, b.total.covered()),
            (1, 0, 1)
        );
        assert_eq!(pc.rows()?.len(), 1);
        assert_eq!(phone.rows()?.len(), 1);
        drop(pc);
        drop(phone);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn clean_device_offline_reviews_and_lost_ack_converge() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "vt-sync-test-{}",
            uuid(&Connection::open_in_memory()?)?
        ));
        let mut pc = Library::open(&root.join("pc"))?;
        let mut phone = Library::open(&root.join("phone"))?;
        let word = |w: &str| Entry {
            word: w.into(),
            meaning: "значение".into(),
            en: "Test.".into(),
            ru: "Тест.".into(),
            context: "A video line.".into(),
            ..Default::default()
        };
        pc.save(&word("remember"))?;
        // This value occurred after two concurrent drill rounds. JSON transport
        // must preserve its last bit or a fresh pull republishes an unchanged library.
        let difficulty = 0.19182128906249998_f64;
        pc.db.execute(
            "INSERT INTO grammar_skill VALUES(?,?)",
            params!["Future arrangement", difficulty],
        )?;
        let server = Server::default();
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        let pulled: f64 = phone
            .db
            .query_row("SELECT difficulty FROM grammar_skill", [], |r| r.get(0))?;
        assert_eq!(difficulty.to_bits(), pulled.to_bits());
        let mut legacy = server.read()?.unwrap();
        legacy.tables.get_mut("grammar_skill").unwrap()[0]["difficulty"] =
            difficulty.next_up().into();
        phone.db.execute(
            "UPDATE android_sync SET base=?",
            [serde_json::to_string(&legacy)?],
        )?;
        phone.db.execute(
            "UPDATE grammar_skill SET difficulty=?",
            [difficulty.next_up()],
        )?;
        sync_db(&mut phone.db, &server)?;
        let repaired: f64 =
            phone
                .db
                .query_row("SELECT difficulty FROM grammar_skill", [], |r| r.get(0))?;
        assert_eq!(repaired.to_bits(), difficulty.to_bits());
        assert_eq!(server.read()?.unwrap().revision, legacy.revision);
        let first = phone.rows()?.remove(0);
        assert_eq!(first.word, "remember");
        pc.save(&word("avoid"))?;
        pc.grade(
            &pc.rows()?.into_iter().find(|r| r.id == first.id).unwrap(),
            Rating::Good,
            false,
        )?;
        phone.grade(&first, Rating::Hard, true)?;
        phone.record_view(&first.id, false)?;
        server.lose_reply.set(true);
        assert!(sync_db(&mut phone.db, &server).is_err());
        sync_db(&mut pc.db, &server)?;
        phone.record_view(&first.id, false)?;
        sync_db(&mut phone.db, &server)?;
        sync_db(&mut pc.db, &server)?;
        let schema = Table::list(&pc.db)?;
        assert_eq!(
            read_local(&pc.db, &schema)?,
            read_local(&phone.db, &schema)?
        );
        let rows = phone.rows()?;
        assert_eq!(rows.len(), 2);
        let reviewed = rows.iter().find(|r| r.id == first.id).unwrap();
        assert_eq!((reviewed.views, reviewed.reviews), (2, 2));
        assert_eq!(
            rows.iter().find(|r| r.word == "avoid").unwrap().context,
            "A video line."
        );
        let generation = server.read()?.unwrap().generation;
        sync_db(&mut pc.db, &server)?;
        assert_eq!(server.read()?.unwrap().generation, generation);
        assert_eq!(server.read()?.unwrap().version, 10);
        // Both devices answered the same prompt offline. Keep the request to
        // learn, the original check time, and the independent reverse mark.
        pc.db
            .execute("INSERT INTO discovery_answers VALUES('know',0,1,33,20)", [])?;
        pc.save(&word("know"))?;
        phone.db.execute(
            "INSERT INTO discovery_answers VALUES('know',0,0,33,10),('know',1,0,33,30)",
            [],
        )?;
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        sync_db(&mut pc.db, &server)?;
        let published = server.read()?.unwrap();
        assert_eq!(published.version, 10);
        let published = published.upgrade()?;
        assert_eq!(published.tables["discovery_answers"].len(), 2);
        assert_eq!(read_local(&phone.db, &schema)?, published.tables);
        assert_eq!(read_local(&pc.db, &schema)?, published.tables);
        assert!(pc.db.query_row(
            "SELECT (learn=1 AND checked_at=10) FROM discovery_answers WHERE reverse=0",
            [],
            |r| r.get::<_, bool>(0)
        )?);
        server
            .file
            .borrow_mut()
            .as_mut()
            .unwrap()
            .tables
            .remove("reviews");
        let before = read_local(&pc.db, &schema)?;
        assert!(sync_db(&mut pc.db, &server).is_err());
        assert_eq!(before, read_local(&pc.db, &schema)?);
        drop((pc, phone));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn temp_root(name: &str) -> Result<std::path::PathBuf> {
        Ok(std::env::temp_dir().join(format!(
            "vt-{name}-{}",
            uuid(&Connection::open_in_memory()?)?
        )))
    }
    fn word(w: &str) -> Entry {
        Entry {
            word: w.into(),
            meaning: "значение".into(),
            en: "Test.".into(),
            ru: "Тест.".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_share_with_another_library_is_refused() -> Result<()> {
        let root = temp_root("sync-foreign")?;
        let mut pc = Library::open(&root.join("pc"))?;
        let mut stranger = Library::open(&root.join("stranger"))?;
        pc.save(&word("remember"))?;
        stranger.save(&word("forget"))?;
        let ours = Server::default();
        let theirs = Server::default();
        sync_db(&mut pc.db, &ours)?;
        sync_db(&mut stranger.db, &theirs)?;
        let id = ours.read()?.unwrap().library.context("Library id")?;
        assert_ne!(Some(&id), theirs.read()?.unwrap().library.as_ref());
        // The same address now answers with somebody else's library.
        *ours.file.borrow_mut() = theirs.read()?;
        pc.save(&word("avoid"))?;
        let schema = Table::list(&pc.db)?;
        let before = read_local(&pc.db, &schema)?;
        let error = sync_db_with(&mut pc.db, &ours, true).unwrap_err();
        assert!(
            format!("{error:#}").contains("different library"),
            "{error:#}"
        );
        assert_eq!(before, read_local(&pc.db, &schema)?);
        assert_eq!(
            ours.read()?.unwrap().library,
            theirs.read()?.unwrap().library
        );
        // A file from an older client carries no id; it is accepted and the
        // next publication restores this library's id.
        let mut legacy = Library::open(&root.join("legacy"))?;
        let server = Server::default();
        legacy.save(&word("know"))?;
        sync_db(&mut legacy.db, &server)?;
        server.file.borrow_mut().as_mut().unwrap().library = None;
        let mut phone = Library::open(&root.join("phone"))?;
        sync_db(&mut phone.db, &server)?;
        phone.save(&word("try"))?;
        sync_db(&mut phone.db, &server)?;
        let bound = server.read()?.unwrap().library.context("Library id")?;
        sync_db(&mut legacy.db, &server)?;
        assert_eq!(server.read()?.unwrap().library, Some(bound));
        drop((pc, stranger, legacy, phone));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn legacy_share_defaults_to_strict_then_exchanges_learn_ahead() -> Result<()> {
        let root = temp_root("sync-ahead")?;
        let mut pc = Library::open(&root.join("pc"))?;
        let mut phone = Library::open(&root.join("phone"))?;
        let server = Server::default();
        sync_db(&mut pc.db, &server)?;
        assert!(server.read()?.is_none());
        pc.save(&word("remember"))?;
        sync_db(&mut pc.db, &server)?;
        {
            let mut file = server.file.borrow_mut();
            let legacy = file.as_mut().unwrap();
            legacy.version = 9;
            legacy.tables.get_mut("study_settings").unwrap()[0].remove("learn_ahead");
        }
        sync_db(&mut phone.db, &server)?;
        assert_eq!(phone.rows()?.len(), 1);
        phone
            .db
            .execute("UPDATE study_settings SET learn_ahead=120", [])?;
        sync_db(&mut phone.db, &server)?;
        sync_db(&mut pc.db, &server)?;
        let ahead: i64 = pc
            .db
            .query_row("SELECT learn_ahead FROM study_settings", [], |r| r.get(0))?;
        assert_eq!(ahead, 120);
        drop((pc, phone));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn malformed_library_file_is_an_error_not_a_crash() -> Result<()> {
        let root = temp_root("sync-malformed")?;
        let mut pc = Library::open(&root.join("pc"))?;
        pc.save(&word("remember"))?;
        let schema = Table::list(&pc.db)?;
        let before = read_local(&pc.db, &schema)?;
        assert!(serde_json::from_slice::<Snapshot>(b"{\"format\":\"VocabularyTrainer\",").is_err());
        let mut v3: Tables = TABLES
            .iter()
            .filter(|&&n| n != "fsrs_weights")
            .map(|&n| (n.to_owned(), vec![]))
            .collect();
        // Rows without the fields the schedule migration reads.
        v3.get_mut("cards").unwrap().push(Row::new());
        v3.get_mut("reviews")
            .unwrap()
            .push(json!({"card": null}).as_object().unwrap().clone());
        let mut broken = vec![json!({
            "format": "VocabularyTrainer", "version": 3, "generation": 1, "revision": "r",
            "parent": null, "writers": {"d": "r"}, "tables": v3
        })];
        let mut v9: Tables = TABLES.iter().map(|&n| (n.to_owned(), vec![])).collect();
        v9.get_mut("study_settings").unwrap().push(Row::new());
        v9.get_mut("reviews")
            .unwrap()
            .push(json!({"id": 1, "rating": 5}).as_object().unwrap().clone());
        let envelope = |version: u32, tables: &Tables| {
            json!({
                "format": "VocabularyTrainer", "version": version, "generation": 1,
                "revision": "r", "parent": null, "writers": {"d": "r"}, "tables": tables
            })
        };
        broken.push(envelope(9, &v9));
        broken.push(envelope(4, &v9));
        broken.push(envelope(0, &v9));
        broken.push(envelope(99, &v9));
        let mut missing = v9.clone();
        missing.remove("cards");
        broken.push(envelope(5, &missing));
        for file in broken {
            let server = Server::default();
            *server.file.borrow_mut() = Some(serde_json::from_value(file)?);
            assert!(sync_db(&mut pc.db, &server).is_err());
            assert_eq!(before, read_local(&pc.db, &schema)?);
        }
        drop(pc);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn weights_trained_on_more_reviews_win_regardless_of_clock() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let schema = Table::list(&db)?;
        let table = schema.iter().find(|t| t.name == "fsrs_weights").unwrap();
        let row = |params: &str, updated_at: i64, reviews: i64| {
            json!({"id": 1, "params": params, "updated_at": updated_at, "reviews": reviews})
                .as_object()
                .unwrap()
                .clone()
        };
        let trained = row("[1]", 100, 900);
        // A fast clock on the other device must not win with a smaller sample.
        let fast_clock = row("[2]", 9_999_999_999, 200);
        for (local, remote) in [(&trained, &fast_clock), (&fast_clock, &trained)] {
            let merged = merge_rows(
                table,
                &[],
                std::slice::from_ref(local),
                std::slice::from_ref(remote),
                false,
            )?;
            assert_eq!(merged, vec![trained.clone()]);
        }
        // Equal samples: the newer optimization, then the server copy.
        let newer = row("[3]", 200, 900);
        let merged = merge_rows(
            table,
            &[],
            std::slice::from_ref(&newer),
            std::slice::from_ref(&trained),
            false,
        )?;
        assert_eq!(merged, vec![newer.clone()]);
        let merged = merge_rows(
            table,
            &[],
            std::slice::from_ref(&trained),
            std::slice::from_ref(&newer),
            false,
        )?;
        assert_eq!(merged, vec![newer.clone()]);
        let same = row("[4]", 200, 900);
        let merged = merge_rows(table, &[], &[same], std::slice::from_ref(&newer), false)?;
        assert_eq!(merged, vec![newer]);
        Ok(())
    }

    #[test]
    fn sync_recovers_when_the_share_goes_back_in_time() -> Result<()> {
        let root = temp_root("sync-recover")?;
        let mut pc = Library::open(&root.join("pc"))?;
        let mut phone = Library::open(&root.join("phone"))?;
        let server = Server::default();
        pc.save(&word("remember"))?;
        pc.save(&word("avoid"))?;
        let card = pc.rows()?.remove(0);
        pc.record_view(&card.id, false)?;
        pc.record_view(&card.id, false)?;
        pc.db
            .execute("INSERT INTO discovery_answers VALUES('know',0,1,33,20)", [])?;
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        let schema = Table::list(&pc.db)?;
        let agreed = server.read()?.unwrap();
        // The share lost a record and a counter went down (e.g. a restored
        // backup). Earlier versions refused every later sync.
        {
            let mut file = server.file.borrow_mut();
            let file = file.as_mut().unwrap();
            file.tables.get_mut("discovery_answers").unwrap().clear();
            file.tables.get_mut("study_views").unwrap()[0].insert("total".into(), json!(1));
            file.generation += 1;
            file.revision = "restored".into();
            file.writers.insert("restore".into(), "restored".into());
        }
        sync_db(&mut pc.db, &server)?;
        let published = server.read()?.unwrap();
        assert_eq!(published.library, agreed.library);
        assert_eq!(published.tables["discovery_answers"].len(), 1);
        assert_eq!(published.tables["study_views"][0]["total"], json!(2));
        assert!(
            agreed
                .writers
                .keys()
                .all(|k| published.writers.contains_key(k))
        );
        assert_eq!(read_local(&pc.db, &schema)?, published.tables);
        sync_db(&mut phone.db, &server)?;
        assert_eq!(read_local(&phone.db, &schema)?, published.tables);

        // The file disappeared: an automatic sync reports it without
        // publishing anywhere; an explicit sync republishes this library.
        *server.file.borrow_mut() = None;
        phone.save(&word("try"))?;
        let error = sync_db(&mut phone.db, &server).unwrap_err();
        assert!(format!("{error:#}").contains("missing"), "{error:#}");
        assert!(server.read()?.is_none());
        sync_db_with(&mut phone.db, &server, true)?;
        let republished = server.read()?.unwrap();
        assert!(republished.generation > published.generation);
        assert_eq!(republished.library, agreed.library);
        assert_eq!(republished.tables["cards"].len(), 3);
        // Other devices continue normally from the republished file.
        sync_db(&mut pc.db, &server)?;
        assert_eq!(
            read_local(&pc.db, &schema)?,
            read_local(&phone.db, &schema)?
        );
        assert_eq!(pc.rows()?.len(), 3);
        drop((pc, phone));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn share_address_is_parsed_and_migrated_once() -> Result<()> {
        let parsed = Share::parse("smb://nas.local/My Share")?.unwrap();
        assert_eq!(parsed.to_string(), "//nas.local/My Share");
        assert_eq!(
            Share::parse("\\\\10.0.0.2\\share\\")?,
            Share::parse("10.0.0.2/share")?
        );
        assert!(Share::parse("  ")?.is_none());
        assert!(Share::parse("host").is_err());
        assert!(Share::parse("host/share/folder").is_err());
        assert!(Share::parse("-oops/share").is_err());
        if std::env::var_os("VT_SYNC_SHARE").is_some()
            || std::env::var_os("VT_SYNC_TEST_FOLDER").is_some()
        {
            return Ok(());
        }
        let root = temp_root("sync-address")?;
        let mut synced = Library::open(&root.join("synced"))?;
        synced.save(&word("remember"))?;
        sync_db(&mut synced.db, &Server::default())?;
        let fresh = Library::open(&root.join("fresh"))?;
        assert_eq!(
            share(&root.join("synced"))?.map(|s| s.to_string()),
            Some("//192.168.31.44/share".into())
        );
        assert!(share(&root.join("fresh"))?.is_none());
        set_share(&root.join("fresh"), "//nas/share")?;
        assert_eq!(
            share(&root.join("fresh"))?.unwrap().to_string(),
            "//nas/share"
        );
        set_share(&root.join("synced"), "")?;
        assert!(share(&root.join("synced"))?.is_none());
        drop((synced, fresh));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
