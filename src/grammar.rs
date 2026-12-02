use crate::design;
use anyhow::{Context, Result};
use chrono::Utc;
use eframe::egui::{self, RichText, Ui};
use crate::library::{Memory, Rating};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Copy)]
struct Situation {
    id: &'static str,
    tense: &'static str,
    scene: &'static str,
    russian: &'static str,
    answer: &'static str,
    form: &'static str,
    reason: &'static str,
}

impl Situation {
    fn family(self) -> &'static str {
        self.id.split('-').next().unwrap()
    }
}

fn situations() -> impl Iterator<Item = Situation> {
    include_str!("../assets/grammar-drills.tsv")
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            let [id, tense, scene, russian, answer, form, reason] =
                fields.try_into().expect("seven drill fields");
            Situation {
                id,
                tense,
                scene,
                russian,
                answer,
                form,
                reason,
            }
        })
}

fn usage_note(tense: &str) -> Option<&'static str> {
    include_str!("../assets/grammar-usage.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find_map(|(topic, note)| (topic == tense).then_some(note))
}

fn examples(ui: &mut Ui, lib: &crate::library::Library, item: Situation) {
    let pairs: Vec<_> = include_str!("../assets/grammar-examples.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(tense, _)| *tense == item.tense)
        .filter_map(|(_, pair)| pair.split_once('\t'))
        .collect();
    let start = item.id.bytes().fold(0usize, |hash, b| {
        hash.wrapping_mul(31).wrapping_add(b as usize)
    });
    for (en, ru) in pairs.iter().cycle().skip(start % pairs.len()).take(2) {
        crate::study::english(ui, lib, en, 18., None, false);
        ui.weak(*ru);
    }
}
#[derive(Default)]
struct TopicStats {
    attempts: i64,
    ratings: [i64; 4],
    due: Vec<i64>,
}

#[derive(Default)]
pub struct Statistics {
    topics: std::collections::BTreeMap<&'static str, TopicStats>,
    rated_today: i64,
    hints_today: i64,
    focus: Option<String>,
}

impl Statistics {
    pub fn load(db: &Connection) -> Result<Self> {
        let mut stats = Self::default();
        let topics: HashMap<_, _> = situations().map(|s| (s.id, s.tense)).collect();
        for &topic in topics.values() {
            stats.topics.entry(topic).or_default();
        }
        // Aggregate reviews before joining them to the lifetime attempt counters.
        // Older installations counted attempts before recording individual grades.
        let mut stmt = db.prepare("WITH ratings AS (
            SELECT prompt, sum(rating='Again') AS again, sum(rating='Hard') AS hard,
                sum(rating='Good') AS good, sum(rating='Easy') AS easy,
                count(*) FILTER (WHERE date(reviewed,'unixepoch','localtime')=date('now','localtime')) AS today,
                count(*) FILTER (WHERE date(reviewed,'unixepoch','localtime')=date('now','localtime')
                    AND json_extract(log,'$.hint_used')=1) AS hints
            FROM grammar_reviews GROUP BY prompt
        )
        SELECT p.prompt,p.attempts,s.due,coalesce(r.again,0),coalesce(r.hard,0),
               coalesce(r.good,0),coalesce(r.easy,0),coalesce(r.today,0),coalesce(r.hints,0)
        FROM grammar_practice p LEFT JOIN grammar_schedule s USING(prompt) LEFT JOIN ratings r USING(prompt)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let prompt: String = row.get(0)?;
            let Some(topic) = topics.get(prompt.as_str()) else {
                continue;
            };
            let entry = stats.topics.entry(topic).or_default();
            entry.attempts += row.get::<_, i64>(1)?;
            if let Some(due) = row.get::<_, Option<i64>>(2)? {
                entry.due.push(due);
            }
            for (i, count) in entry.ratings.iter_mut().enumerate() {
                *count += row.get::<_, i64>(3 + i)?;
            }
            stats.rated_today += row.get::<_, i64>(7)?;
            stats.hints_today += row.get::<_, i64>(8)?;
        }
        stats.focus = db.query_row("SELECT tense FROM grammar_skill WHERE difficulty > 0.35 ORDER BY difficulty DESC, tense LIMIT 1", [], |r| r.get(0)).optional()?;
        Ok(stats)
    }

    pub fn show(&self, ui: &mut Ui) {
        ui.label(format!(
            "Rated today: {}   ·   With a hint: {}",
            self.rated_today, self.hints_today
        ));
        if let Some(tense) = &self.focus {
            ui.label(format!("Needs practice: {tense}"));
        }
        ui.add_space(8.);
        ui.heading("Practice by tense");
        let now = Utc::now().timestamp();
        egui::ScrollArea::both()
            .id_salt("tense-statistics")
            .show(ui, |ui| {
                egui::Grid::new("tense-counts")
                    .striped(true)
                    .spacing([12., 7.])
                    .show(ui, |ui| {
                        for h in [
                            "Tense", "Attempts", "Again", "Hard", "Good", "Easy", "Due now",
                        ] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for (topic, stats) in &self.topics {
                            ui.label(*topic);
                            ui.label(stats.attempts.to_string());
                            for grade in stats.ratings {
                                ui.label(grade.to_string());
                            }
                            ui.label(stats.due.iter().filter(|t| **t <= now).count().to_string());
                            ui.end_row();
                        }
                    });
                if self
                    .topics
                    .values()
                    .any(|s| s.attempts > s.ratings.iter().sum::<i64>())
                {
                    ui.weak("Attempts include practice from before grades were recorded.");
                }
            });
    }
}

#[derive(Default)]
pub struct Drill {
    queue: VecDeque<Situation>,
    total: usize,
    completed: usize,
    retries: usize,
    missed: HashSet<&'static str>,
    revealed: bool,
    hint: bool,
    waiting: bool,
}

impl Drill {
    fn start(&mut self, db: &Connection, now: i64) -> Result<()> {
        let mut stmt = db.prepare(
            "SELECT p.last_seen, s.due, random(), random(), json_extract(s.schedule,'$.difficulty')
            FROM (SELECT ?1 AS prompt) i LEFT JOIN grammar_practice p USING(prompt)
            LEFT JOIN grammar_schedule s USING(prompt)",
        )?;
        let difficulty: HashMap<String, f64> = db
            .prepare("SELECT tense,difficulty FROM grammar_skill")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut due = Vec::new();
        let mut candidates = Vec::new();
        for item in situations() {
            let (seen, scheduled, tie, random, phrase_difficulty) =
                stmt.query_row([item.id], |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<f64>>(4)?.unwrap_or_default(),
                    ))
                })?;
            if let Some(time) = scheduled {
                if time > now {
                    continue;
                }
                due.push((time, tie, item, phrase_difficulty));
            }
            candidates.push((seen.unwrap_or(0), tie, random, item));
        }
        due.sort_by_key(|&(time, tie, _, _)| (time, tie));
        candidates.sort_by_key(|&(seen, tie, _, _)| (seen, tie));

        // Give each tense a pool of distinct situations. Draw from weaker
        // tenses more often, using a fresh random order for every round.
        let mut pools = HashMap::new();
        let mut tickets = Vec::new();
        for (seen, _, random, item) in candidates {
            let pool = pools.entry(item.tense).or_insert_with(HashSet::new);
            if pool.len() >= 12 || !pool.insert(item.family()) {
                continue;
            }
            let uniform = ((random as u64 >> 11) + 1) as f64 / (1u64 << 53) as f64;
            let difficulty = difficulty.get(item.tense).copied().unwrap_or(0.35);
            let weight = 1. + 5. * difficulty;
            tickets.push((seen != 0, -uniform.ln() / weight, item));
        }
        tickets.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

        let mut round = Vec::<Situation>::new();
        // Reserve room both for overdue individual phrases and for a different
        // situation in the weakest tense. Keep the round at six situations.
        if let Some(hardest) = due.iter().rev().max_by(|a, b| a.3.total_cmp(&b.3)) {
            round.push(hardest.2);
            if let Some(oldest) = due.iter().find(|d| d.2.family() != hardest.2.family()) {
                round.push(oldest.2);
            }
        }
        let weak_example = tickets
            .iter()
            .map(|t| t.2)
            .filter(|item| round.iter().all(|s| s.family() != item.family()))
            .filter_map(|item| {
                difficulty
                    .get(item.tense)
                    .filter(|d| **d > 0.35)
                    .map(|d| (d, item))
            })
            .rev()
            .max_by(|a, b| a.0.total_cmp(b.0));
        if let Some((_, item)) = weak_example {
            round.push(item);
        }
        for per_tense in [1, 3, 6] {
            for item in tickets.iter().map(|t| t.2).chain(due.iter().map(|d| d.2)) {
                if round.len() == 6 {
                    break;
                }
                if round.iter().any(|s| s.family() == item.family())
                    || round.iter().filter(|s| s.tense == item.tense).count() >= per_tense
                {
                    continue;
                }
                round.push(item);
                if per_tense == 1
                    && round.iter().map(|s| s.tense).collect::<HashSet<_>>().len() >= 3
                {
                    break;
                }
            }
        }
        *self = Self {
            waiting: round.is_empty(),
            total: round.len(),
            queue: round.into(),
            ..Default::default()
        };
        Ok(())
    }

    fn rate(&mut self, db: &Connection, rating: Rating) -> Result<()> {
        let item = *self.queue.front().context("No current situation")?;
        let again = rating == Rating::Again;
        let tx = db.unchecked_transaction()?;
        let now = Utc::now();
        tx.execute("INSERT INTO grammar_practice(prompt,attempts,last_seen) VALUES(?,1,?) ON CONFLICT(prompt) DO UPDATE SET attempts=attempts+1,last_seen=excluded.last_seen", params![item.id,now.timestamp()])?;
        let prior: Option<String> = tx
            .query_row(
                "SELECT schedule FROM grammar_schedule WHERE prompt=?",
                [item.id],
                |r| r.get(0),
            )
            .optional()?;
        let weights = crate::library::load_weights(db);
        let fsrs = crate::library::scheduler(&weights);
        let state = match prior
            .as_deref()
            .map(|s| serde_json::from_str::<Memory>(s))
        {
            None => None,
            Some(Ok(memory)) => Some(memory),
            Some(Err(_)) => {
                let rows: Vec<(String, i64, bool)> = tx
                    .prepare(
                        "SELECT rating,reviewed,coalesce(json_extract(log,'$.hint_used'),0) FROM grammar_reviews WHERE prompt=? ORDER BY reviewed,id",
                    )?
                    .query_map([item.id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let mut history = vec![];
                for (label, time, hinted) in rows {
                    history.push((time, crate::library::rating_label(&label)?, hinted));
                }
                Some(crate::library::rebuild_memory(&fsrs, 0.9, &history, item.id).0)
            }
        };
        let seed = format!("{}:{}:{rating:?}", item.id, now.timestamp());
        let (memory, due, mut log) =
            crate::library::schedule_review(&fsrs, state, now, rating, self.hint, 0.9, &seed)?;
        tx.execute(
            "INSERT INTO grammar_schedule(prompt,schedule,due) VALUES(?,?,?)
            ON CONFLICT(prompt) DO UPDATE SET schedule=excluded.schedule,due=excluded.due",
            params![item.id, serde_json::to_string(&memory)?, due],
        )?;
        // An immediate retry still schedules the phrase, but the tense score
        // measures the first attempt at each situation in this round.
        if !self.missed.contains(item.id) {
            let signal: f64 = match rating {
                Rating::Again => 1.0,
                Rating::Hard => 0.75,
                Rating::Good => 0.20,
                Rating::Easy => 0.0,
            };
            let signal = if self.hint {
                (signal + 0.10).min(1.0)
            } else {
                signal
            };
            log["topic"] = item.tense.into();
            log["skill_signal"] = signal.into();
            tx.execute("INSERT INTO grammar_skill(tense,difficulty) VALUES(?1,0.75*0.35+0.25*?2) ON CONFLICT(tense) DO UPDATE SET difficulty=0.75*difficulty+0.25*?2",params![item.tense,signal])?;
        }
        tx.execute(
            "INSERT INTO grammar_reviews(id,prompt,rating,reviewed,due,log)
            VALUES(lower(hex(randomblob(16))),?,?,?,?,?)",
            params![
                item.id,
                format!("{rating:?}"),
                now.timestamp(),
                due,
                serde_json::to_string(&log)?
            ],
        )?;
        tx.commit()?;
        if again {
            self.missed.insert(item.id);
        }
        self.queue.pop_front();
        if again {
            self.retries += 1;
            self.queue.insert(2.min(self.queue.len()), item);
        } else {
            self.completed += 1;
        }
        self.revealed = false;
        self.hint = false;
        Ok(())
    }

    pub fn hide_answer(&mut self) {
        self.revealed = false;
        self.hint = false;
    }
    pub fn show(
        &mut self,
        ui: &mut Ui,
        lib: &crate::library::Library,
        reverse: bool,
    ) -> Result<()> {
        let db = &lib.db;
        let Some(item) = self.queue.front().copied() else {
            if self.waiting {
                ui.heading("You’re up to date");
            } else if self.total == 0 {
                ui.heading("What would you say?");
                ui.label(if reverse {
                    "Read the English line, then say it in Russian."
                } else {
                    "Read the Russian line and say it in English."
                });
            } else {
                ui.heading("Round complete");
                ui.label(format!(
                    "{} situations practised · {} retries",
                    self.completed, self.retries
                ));
            }
            ui.add_space(10.);
            let label = if self.total == 0 {
                "Start drill"
            } else {
                "Next round"
            };
            if ui
                .add_sized([ui.available_width(), 50.], design::primary(label))
                .clicked()
            {
                self.start(db, Utc::now().timestamp())?;
            }
            return Ok(());
        };
        ui.label(format!(
            "{} of {} situations complete",
            self.completed, self.total
        ));
        let height = (ui.available_height() - 65.).max(80.);
        egui::ScrollArea::vertical()
            .id_salt(item.id)
            .max_height(height)
            .show(ui, |ui| {
                design::surface(ui).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(if reverse {
                            "Say it in Russian"
                        } else {
                            "Say it in English"
                        })
                        .color(design::accent(ui)),
                    );
                    if !reverse {
                        ui.weak(item.scene);
                    }
                    ui.add_space(5.);
                    let fill = if ui.visuals().dark_mode {
                        egui::Color32::from_rgb(47, 54, 48)
                    } else {
                        egui::Color32::from_rgb(231, 240, 230)
                    };
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(8)
                        .inner_margin(16)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                if reverse {
                                    crate::study::reverse_prompt(
                                        ui,
                                        lib,
                                        item.answer,
                                        24.,
                                        None,
                                        self.revealed,
                                    );
                                } else {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(item.russian).size(25.).strong(),
                                        )
                                        .halign(egui::Align::Center)
                                        .wrap(),
                                    );
                                }
                            });
                        });
                    if !reverse && !self.revealed {
                        if self.hint {
                            ui.label(format!("Verb form · {}", item.form));
                        } else if ui.button("Show a hint").clicked() {
                            self.hint = true;
                        }
                    }
                });
                if self.revealed {
                    ui.add_space(8.);
                    let fill = if ui.visuals().dark_mode {
                        egui::Color32::from_rgb(37, 39, 34)
                    } else {
                        egui::Color32::from_rgb(248, 247, 239)
                    };
                    design::surface(ui).fill(fill).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if reverse {
                            ui.label("One way to say it");
                            ui.label(RichText::new(item.russian).size(24.));
                            ui.weak(item.scene);
                        } else {
                            ui.label("One way to say it");
                            crate::study::english(ui, lib, item.answer, 26., None, true);
                        }
                        ui.add_space(5.);
                        ui.label(RichText::new(format!("{} · {}", item.tense, item.form)).strong());
                        ui.add(egui::Label::new(item.reason).wrap());
                        ui.separator();
                        if let Some(note) = usage_note(item.tense) {
                            ui.label(
                                RichText::new("When to use it")
                                    .size(14.)
                                    .color(design::accent(ui)),
                            );
                            ui.add(egui::Label::new(note).wrap());
                            ui.separator();
                        }
                        ui.small(format!("More examples · {}", item.tense));
                        examples(ui, lib, item);
                    });
                }
            });
        ui.add_space(8.);
        if self.revealed {
            if let Some(rating) = design::rating_buttons(ui) {
                self.rate(db, rating)?;
            }
        } else if ui
            .add_sized(
                [ui.available_width(), 50.],
                design::primary("Show a response"),
            )
            .clicked()
        {
            self.revealed = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    #[test]
    fn every_topic_has_distinct_prompts_and_followup_examples() {
        let mut ids = HashSet::new();
        let mut topics = HashSet::new();
        for item in situations() {
            assert!(ids.insert(item.id));
            topics.insert(item.tense);
            assert!(
                [
                    item.scene,
                    item.russian,
                    item.answer,
                    item.form,
                    item.reason
                ]
                .iter()
                .all(|s| !s.trim().is_empty())
            );
        }
        for topic in topics {
            assert!(
                usage_note(topic).is_some_and(|note| !note.trim().is_empty()),
                "Missing usage note for {topic}"
            );
            let pairs: HashSet<_> = include_str!("../assets/grammar-examples.tsv")
                .lines()
                .filter_map(|line| line.split_once('\t'))
                .filter(|(t, _)| *t == topic)
                .filter_map(|(_, pair)| pair.split_once('\t'))
                .filter(|(en, ru)| !en.is_empty() && !ru.is_empty())
                .collect();
            assert!(pairs.len() >= 2, "Missing examples for {topic}");
        }
    }
    #[test]
    fn hinted_success_is_between_independent_success_and_a_miss() -> Result<()> {
        let mut results = Vec::new();
        let item = situations().next().unwrap();
        for (hint, rating) in [
            (false, Rating::Easy),
            (false, Rating::Good),
            (true, Rating::Good),
            (false, Rating::Hard),
            (false, Rating::Again),
        ] {
            let db = Connection::open_in_memory()?;
            db.execute_batch(include_str!("schema.sql"))?;
            let mut drill = Drill {
                queue: [item].into(),
                hint,
                revealed: true,
                ..Default::default()
            };
            drill.rate(&db, rating)?;
            results.push(
                db.query_row("SELECT difficulty FROM grammar_skill", [], |r| {
                    r.get::<_, f64>(0)
                })?,
            );
            assert!(!drill.hint);
            assert_eq!(drill.completed, usize::from(rating != Rating::Again));
        }
        assert!(results.windows(2).all(|w| w[0] < w[1]));
        Ok(())
    }
    #[test]
    fn statistics_keep_legacy_attempts_and_count_each_rated_answer_once() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let first = situations().next().unwrap();
        let other = situations().find(|s| s.tense != first.tense).unwrap();
        for item in [first, other] {
            db.execute("INSERT INTO grammar_practice VALUES(?,3,1)", [item.id])?;
        }
        let mut drill = Drill {
            queue: [first, other].into(),
            ..Default::default()
        };
        drill.rate(&db, Rating::Again)?;
        drill.hint = true;
        drill.rate(&db, Rating::Good)?;
        drill.rate(&db, Rating::Easy)?;
        db.execute(
            "UPDATE grammar_reviews SET reviewed=1 WHERE rating='Again'",
            [],
        )?;
        let stats = Statistics::load(&db)?;
        assert_eq!(
            stats.topics.len(),
            situations().map(|s| s.tense).collect::<HashSet<_>>().len()
        );
        assert_eq!((stats.rated_today, stats.hints_today), (2, 1));
        assert_eq!(stats.topics[first.tense].attempts, 5);
        assert_eq!(stats.topics[first.tense].ratings, [1, 0, 0, 1]);
        assert_eq!(stats.topics[first.tense].due.len(), 1);
        assert_eq!(stats.topics[other.tense].ratings, [0, 0, 1, 0]);
        assert_eq!(stats.focus.as_deref(), Some(first.tense));
        Ok(())
    }
    #[test]
    fn weak_tense_and_individual_due_phrase_survive_a_new_round() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let item = situations().next().unwrap();
        // Older installations have attempt counts without individual FSRS states.
        db.execute("INSERT INTO grammar_practice VALUES(?,4,1)", [item.id])?;
        let mut drill = Drill {
            queue: [item].into(),
            hint: true,
            ..Default::default()
        };
        drill.rate(&db, Rating::Hard)?;
        let (due, reviewed, hinted): (i64, i64, bool) = db.query_row(
            "SELECT due,reviewed,json_extract(log,'$.hint_used') FROM grammar_reviews WHERE rating='Hard'",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        assert!(hinted && due > reviewed && due - reviewed >= 500 && due - reviewed <= 700);
        assert_eq!(
            db.query_row(
                "SELECT attempts FROM grammar_practice WHERE prompt=?",
                [item.id],
                |r| r.get::<_, i64>(0)
            )?,
            5
        );
        let mut next = Drill::default();
        next.start(&db, due - 1)?;
        assert!(!next.queue.iter().any(|s| s.id == item.id));
        assert!(next.queue.iter().any(|s| s.tense == item.tense));
        next.start(&db, due)?;
        assert_eq!(next.queue.front().unwrap().id, item.id);
        assert!(
            next.queue
                .iter()
                .any(|s| s.tense == item.tense && s.family() != item.family())
        );
        assert_eq!(next.total, 6);
        Ok(())
    }

    #[test]
    fn mixed_round_requeues_misses_and_keeps_word_reviews_separate() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let mut drill = Drill::default();
        drill.start(&db, Utc::now().timestamp())?;
        let ids = |d: &Drill| d.queue.iter().map(|i| i.id).collect::<HashSet<_>>();
        let initial = ids(&drill);
        assert_eq!(initial.len(), 6);
        assert!(
            drill
                .queue
                .iter()
                .map(|i| i.tense)
                .collect::<HashSet<_>>()
                .len()
                >= 3
        );
        let first_tense = drill.queue[0].tense;
        let first = drill.queue[0].id;
        drill.rate(&db, Rating::Again)?;
        assert_eq!(drill.queue[2].id, first);
        assert!(
            db.query_row(
                "SELECT difficulty FROM grammar_skill WHERE tense=?",
                [first_tense],
                |r| r.get::<_, f64>(0)
            )? > 0.35
        );
        while !drill.queue.is_empty() {
            drill.rate(&db, Rating::Good)?;
        }
        assert_eq!(drill.completed, 6);
        assert_eq!(
            db.query_row(
                "SELECT attempts FROM grammar_practice WHERE prompt=?",
                [first],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM reviews", [], |r| r.get::<_, i64>(0))?,
            0
        );
        drill.start(&db, Utc::now().timestamp())?;
        assert!(ids(&drill).is_disjoint(&initial));
        Ok(())
    }
}
