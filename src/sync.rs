//! A portable, versioned snapshot of user data. Static dictionaries and device
//! paths never enter the exchange file. See SYNC.md for the Android contract.
use crate::library::{
    Memory, Rating, rating_label, rebuild_memory, schedule_review, scheduler,
};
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
    tables: Tables,
}
// Compare and merge a single internal schema, including when the common baseline
// or an acknowledged pending upload was written before discovery existed.
impl Snapshot {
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
        Ok(self)
    }
    fn publication(mut self) -> Self {
        if self
            .tables
            .get("fsrs_weights")
            .is_some_and(|rows| !rows.is_empty())
        {
            // Personalized weights need version 4 readers.
            return self;
        }
        self.tables.remove("fsrs_weights");
        if REVERSE_TABLES
            .iter()
            .any(|&name| !self.tables[name].is_empty())
        {
            self.version = 3;
            return self;
        }
        for name in REVERSE_TABLES {
            self.tables.remove(name);
        }
        self.version = 2;
        if self.tables["discovery_answers"].is_empty() {
            self.version = 1;
            self.tables.remove("discovery_answers");
        }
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
        let mut jobs: Vec<(usize, f32, Vec<(i64, Rating, bool)>, i64)> = vec![];
        for (index, row) in tables[table].iter().enumerate() {
            let fresh = row
                .get("schedule")
                .and_then(|v| v.as_str())
                .map(|s| serde_json::from_str::<Memory>(s).is_ok())
                .unwrap_or(false);
            if fresh {
                continue;
            }
            let retention = if table == "grammar_schedule" {
                0.9
            } else {
                let priority = if table == "cards" {
                    row.get("priority")
                } else {
                    tables["cards"]
                        .iter()
                        .find(|c| &c["id"] == &row[link])
                        .and_then(|c| c.get("priority"))
                }
                .and_then(|p| p.as_i64())
                .unwrap_or(0);
                if priority == 1 {
                    0.93
                } else {
                    0.9
                }
            };
            let mut history: Vec<(i64, String, Rating, bool)> = vec![];
            for e in tables[log]
                .iter()
                .filter(|r| &r[link] == &row[key])
            {
                history.push((
                    e["reviewed"].as_i64().context("Invalid review time")?,
                    e["id"].as_str().unwrap_or_default().to_owned(),
                    rating(&e["rating"])?,
                    e["log"]
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .is_some_and(|details| details["hint_used"] == true),
                ));
            }
            history.sort_by_key(|(reviewed, id, _, _)| (*reviewed, id.clone()));
            let timeline = history
                .into_iter()
                .map(|(reviewed, _, grade, hinted)| (reviewed, grade, hinted))
                .collect();
            let keep_due = row["due"].as_i64().unwrap_or(0);
            jobs.push((index, retention, timeline, keep_due));
        }
        for (index, retention, history, keep_due) in jobs {
            let id = tables[table][index][key].clone();
            let key_str = id.as_str().unwrap_or_default();
            let (memory, due) = if history.is_empty() {
                (Memory::default(), keep_due)
            } else {
                rebuild_memory(&fsrs, retention, &history, key_str)
            };
            let rows = tables.get_mut(table).context("Incomplete snapshot")?;
            rows[index]["schedule"] = serde_json::to_string(&memory)?.into();
            rows[index]["due"] = due.into();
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
        serde_json::to_string(&self.key.iter().map(|k| &row[k]).collect::<Vec<_>>()).unwrap()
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
                rating(&r["rating"])?;
                ensure!(
                    serde_json::from_str::<Value>(r["log"].as_str().unwrap())?.is_object(),
                    "Invalid review log"
                );
            }
            if self.name == "discovery_answers" {
                ensure!(
                    !r["word"].as_str().unwrap().trim().is_empty()
                        && matches!(r["reverse"].as_i64(), Some(0 | 1))
                        && matches!(r["learn"].as_i64(), Some(0 | 1))
                        && matches!(r["rank"].as_i64(), Some(1..=5000)),
                    "Invalid discovery decision"
                );
            }
            if self.name == "reverse_study" {
                ensure!(
                    r["reviews"].as_i64().unwrap() >= 0 && r["views"].as_i64().unwrap() >= 0,
                    "Invalid reverse counters"
                );
                if r["reviews"] != 0 || !r["schedule"].is_null() {
                    serde_json::from_str::<Memory>(
                        r["schedule"].as_str().context("Missing reverse schedule")?,
                    )?;
                }
            }
            if self.name == "grammar_schedule" {
                serde_json::from_str::<Memory>(r["schedule"].as_str().unwrap())?;
            }
            if self.name == "fsrs_weights" {
                ensure!(
                    r["id"] == 1
                        && r["params"].is_string()
                        && r["updated_at"].as_i64().is_some()
                        && r["reviews"].as_i64().is_some(),
                    "Invalid weights row"
                );
                let weights: Vec<f32> =
                    serde_json::from_str(r["params"].as_str().unwrap())?;
                ensure!(
                    fsrs::FSRS::new(&weights).is_ok(),
                    "Invalid weights"
                );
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
            json!({"id":1,"daily_limit":50,"new_limit":50,"recall_goal":5}),
        ),
        ("presentation_settings", json!({"id":1,"reverse":0})),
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
        s.format == "VocabularyTrainer" && s.version == 4,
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

fn merge_rows(t: &Table, base: &[Row], local: &[Row], remote: &[Row]) -> Result<Vec<Row>> {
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
        // Keep a prompt and its translation/credit from the same editor.
        let prompt_changed = t.name == "cards"
            && ["en", "ru", "credit"]
                .iter()
                .any(|&c| b.map(|x| &x[c]) != Some(&l[c]));
        for (c, _, _) in &t.columns {
            let before = b.map(|b| &b[c]);
            let lv = &l[c];
            let rv = &r[c];
            let merged = match (t.name, c.as_str()) {
                ("discovery_answers", "learn") => lv.as_i64().max(rv.as_i64()).unwrap().into(),
                ("discovery_answers", "checked_at") => lv.as_i64().min(rv.as_i64()).unwrap().into(),
                ("study_views", "total")
                | ("reverse_study", "views")
                | ("grammar_practice", "attempts") => {
                    let old = before.and_then(Value::as_i64).unwrap_or(0);
                    let a = lv.as_i64().unwrap();
                    let z = rv.as_i64().unwrap();
                    ensure!(a >= old && z >= old, "Invalid counter in {}", t.name);
                    (z.checked_add(a - old).context("Counter overflow")?).into()
                }
                ("grammar_practice", "last_seen") => lv.as_i64().max(rv.as_i64()).unwrap().into(),
                ("cards", "en" | "ru" | "credit") if prompt_changed => lv.clone(),
                ("fsrs_weights", "updated_at") => lv
            .as_i64()
            .unwrap()
            .max(rv.as_i64().unwrap())
            .into(),
        ("fsrs_weights", _) => {
            // Newest optimization wins on both sides, so the devices
            // converge on one shared model.
            let lu = l["updated_at"].as_i64().unwrap();
            let ru = r["updated_at"].as_i64().unwrap();
            if ru >= lu { rv.clone() } else { lv.clone() }
        }
        _ if before != Some(lv) => lv.clone(),
                _ => continue,
            };
            r[c] = merged;
        }
    }
    Ok(rows)
}
fn events<'a>(data: &'a Tables, table: &str, key: &str, id: &Value) -> Vec<&'a Row> {
    data[table].iter().filter(|r| &r[key] == id).collect()
}
fn merge(base: &Tables, mut local: Tables, remote: &Tables, schema: &[Table]) -> Result<Tables> {
    let mut base = base.clone();
    align_cards(&mut local, remote);
    align_cards(&mut base, remote);
    let mut out = Tables::new();
    for t in schema {
        out.insert(
            t.name.to_owned(),
            merge_rows(t, &base[t.name], &local[t.name], &remote[t.name])?,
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
                    .find(|r| &r[key] == &id)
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
            let prior = base[table].iter().find(|r| &r[key] == &id);
            let state = prior
                .and_then(|r| r["schedule"].as_str())
                .and_then(|s| serde_json::from_str::<Memory>(s).ok());
            let replay_all = state.is_none();
            let mut memory = state;
            let mut timeline = events(&out, log, link, &id);
            if !replay_all {
                timeline.retain(|r| !known.contains(&r["id"]));
            }
            timeline.sort_by_key(|r| (r["reviewed"].as_i64(), r["id"].as_str()));
            let priority = if table == "reverse_study" {
                out["cards"]
                    .iter()
                    .find(|r| &r["id"] == &id)
                    .and_then(|r| r.get("priority"))
            } else {
                row.get("priority")
            };
            let retention = if priority == Some(&json!(1)) {
                0.93
            } else {
                0.9
            };
            let base_reviews = if replay_all {
                0
            } else {
                prior.and_then(|r| r["reviews"].as_i64()).unwrap_or(0)
            };
            let mut due = prior.and_then(|r| r["due"].as_i64()).unwrap_or(0);
            let id_str = id.as_str().unwrap_or_default();
            for r in timeline {
                let reviewed = r["reviewed"].as_i64().context("Invalid review time")?;
                let at = chrono::DateTime::from_timestamp(reviewed, 0)
                    .context("Invalid review time")?;
                let details: Value =
                    serde_json::from_str(r["log"].as_str().context("Invalid log")?)?;
                let grade = rating(&r["rating"])?;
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
struct Smb<'a>(&'a str);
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
            self.0,
        ]);
        c
    }
}
#[cfg(target_os = "android")]
impl Store for Smb<'_> {
    fn read(&self) -> Result<Option<Snapshot>> {
        crate::mobile::read(self.0)?
            .map(|bytes| serde_json::from_slice(&bytes).context("Unreadable library.json"))
            .transpose()
    }
    fn publish(&self, snapshot: &Snapshot) -> Result<bool> {
        crate::mobile::publish(self.0, &serde_json::to_vec(snapshot)?)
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
        let written = child.stdin.take().unwrap().write_all(&data);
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

fn sync_db(db: &mut Connection, store: &impl Store) -> Result<bool> {
    db.execute_batch(
        "PRAGMA foreign_keys=ON; CREATE TABLE IF NOT EXISTS android_sync(
        id INTEGER PRIMARY KEY CHECK(id=1), device TEXT NOT NULL, base TEXT, pending TEXT);
        INSERT OR IGNORE INTO android_sync(id,device) VALUES(1,lower(hex(randomblob(16))));",
    )?;
    let schema = Table::list(db)?;
    let mut changed = false;
    for _ in 0..4 {
        let remote = store.read()?.map(Snapshot::upgrade).transpose()?;
        if let Some(r) = &remote {
            validate(r, &schema)?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (device, base, pending): (String, Option<String>, Option<String>) = tx.query_row(
            "SELECT device,base,pending FROM android_sync WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut base: Option<Snapshot> = base
            .as_deref()
            .map(serde_json::from_str::<Snapshot>)
            .transpose()?
            .map(Snapshot::upgrade)
            .transpose()?;
        // A disconnect after the rename can lose its reply. Later writers
        // carry our acknowledgement forward, even after several more syncs.
        let had_pending = pending.is_some();
        if let Some(pending) = pending {
            let p = serde_json::from_str::<Snapshot>(&pending)?.upgrade()?;
            if remote.as_ref().and_then(|r| r.writers.get(&device)) == Some(&p.revision) {
                base = Some(p);
            }
        }
        if let Some(b) = &base {
            ensure!(
                remote.as_ref().is_some_and(|r| r.generation > b.generation
                    || (r.generation == b.generation && r.revision == b.revision)),
                "Server snapshot missing or older than the last sync; local library retained"
            );
        }
        if let (Some(previous), Some(incoming)) = (&base, &remote) {
            ensure!(
                previous
                    .writers
                    .keys()
                    .all(|k| incoming.writers.contains_key(k)),
                "Server library belongs to a different sync history"
            );
            if previous.revision == incoming.revision {
                ensure!(
                    same_published_tables(&previous.tables, &incoming.tables),
                    "Server file changed without a new revision"
                );
            } else {
                // Protocol v1 is additive; a truncated file must never wipe a device.
                let mut prior = previous.tables.clone();
                align_cards(&mut prior, &incoming.tables);
                for t in &schema {
                    let keys: HashSet<_> =
                        incoming.tables[t.name].iter().map(|r| t.id(r)).collect();
                    ensure!(
                        prior[t.name].iter().all(|r| keys.contains(&t.id(r))),
                        "Server snapshot lost records in {}",
                        t.name
                    );
                }
            }
        }
        let local = read_local(&tx, &schema)?;
        let same_base = base
            .as_ref()
            .zip(remote.as_ref())
            .is_some_and(|(b, r)| b.revision == r.revision && b.tables == r.tables);
        if !had_pending && same_base && remote.as_ref().is_some_and(|r| local == r.tables) {
            return Ok(changed);
        }
        let defaults = default_tables(&schema);
        // A new phone can be the first device to run. Leave an empty share
        // available for the first device that actually has data to publish.
        if remote.is_none() && local == defaults {
            return Ok(changed);
        }
        let merged = match &remote {
            None => local.clone(),
            Some(r) if same_base || local == r.tables => local.clone(),
            Some(r) if local == defaults || base.as_ref().is_some_and(|b| b.tables == local) => {
                r.tables.clone()
            }
            Some(r) => merge(
                base.as_ref().map(|s| &s.tables).unwrap_or(&defaults),
                local.clone(),
                &r.tables,
                &schema,
            )?,
        };
        if merged != local {
            for t in &schema {
                t.validate(&merged[t.name])?;
            }
            replace_local(&tx, &schema, &merged)?;
            changed = true;
        }
        let pending = if remote.as_ref().is_none_or(|r| r.tables != merged) {
            let revision = uuid(&tx)?;
            let mut writers = remote
                .as_ref()
                .map(|r| r.writers.clone())
                .unwrap_or_default();
            writers.insert(device.clone(), revision.clone());
            let snapshot = Snapshot {
                format: "VocabularyTrainer".into(),
                version: 4,
                generation: remote.as_ref().map_or(1, |r| r.generation + 1),
                revision,
                parent: remote.as_ref().map(|r| r.revision.clone()),
                writers,
                tables: merged,
            };
            validate(&snapshot, &schema)?;
            Some(snapshot.publication())
        } else {
            None
        };
        tx.execute(
            "UPDATE android_sync SET base=?,pending=? WHERE id=1",
            params![
                remote.as_ref().map(serde_json::to_string).transpose()?,
                pending.as_ref().map(serde_json::to_string).transpose()?
            ],
        )?;
        tx.commit()?;
        let Some(p) = pending else {
            return Ok(changed);
        };
        if store.publish(&p)? {
            db.execute(
                "UPDATE android_sync SET base=pending,pending=NULL WHERE id=1",
                [],
            )?;
            return Ok(changed);
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    bail!("Another device is syncing. Try again shortly.")
}

pub fn run(root: &Path, folder: &str) -> Result<bool> {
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
    sync_db(&mut db, &Smb(folder))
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
        sync_db(&mut phone.db, &server)?;
        sync_db(&mut pc.db, &server)?;
        sync_db(&mut phone.db, &server)?;
        assert_eq!(server.read()?.unwrap().version, 3);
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
        assert_eq!(pc.daily_progress()?, (3, 1));
        assert_eq!(pc.new_progress()?, (1, 1));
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
        assert_eq!(pc.daily_progress()?, (3, 3));
        assert!(pc.grade(&row, Rating::Good, false).is_err());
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
        tables
            .get_mut("cards")
            .unwrap()
            .push(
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
        tables
            .get_mut("reviews")
            .unwrap()
            .push(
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
            tables,
        };
        let upgraded = snapshot.upgrade()?;
        assert_eq!(upgraded.version, 4);
        assert!(upgraded.tables["fsrs_weights"].is_empty());
        let schedule = upgraded.tables["cards"][0]["schedule"]
            .as_str()
            .context("Missing schedule")?;
        let memory: crate::library::Memory = serde_json::from_str(schedule)?;
        assert!(memory.last_review.is_some());
        assert!(upgraded.tables["cards"][0]["due"].as_i64().unwrap() > 1700000000);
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
        assert_eq!(server.read()?.unwrap().version, 1);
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
        assert_eq!(published.version, 2);
        let published = published.upgrade()?;
        assert_eq!(published.tables["discovery_answers"].len(), 2);
        assert_eq!(read_local(&phone.db, &schema)?, published.tables);
        assert_eq!(read_local(&pc.db, &schema)?, published.tables);
        assert_eq!(
            pc.db.query_row(
                "SELECT (learn=1 AND checked_at=10) FROM discovery_answers WHERE reverse=0",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            true
        );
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
}
