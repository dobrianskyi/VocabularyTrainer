use crate::design;
use crate::library::{Memory, Rating};
use anyhow::{Context, Result};
use chrono::Utc;
use eframe::egui::{self, RichText, Ui};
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
    bank(false)
}

/// The full drills, or the base set: three key examples per tense
/// (statement, negative, question) to learn before the full drills.
fn bank(core: bool) -> impl Iterator<Item = Situation> {
    if core {
        include_str!("../assets/grammar-core.tsv")
    } else {
        include_str!("../assets/grammar-drills.tsv")
    }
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

/// What a tense is for: purpose, a model sentence and what would be lost
/// with the nearest other tense (assets/grammar-usage.tsv).
#[derive(Clone, Copy)]
struct Usage {
    why: &'static str,
    en: &'static str,
    ru: &'static str,
    instead: &'static str,
}

fn usage_note(tense: &str) -> Option<Usage> {
    include_str!("../assets/grammar-usage.tsv").lines().find_map(|line| {
        let [topic, why, en, ru, instead] = line.split('\t').collect::<Vec<_>>()[..] else {
            return None;
        };
        (topic == tense).then_some(Usage { why, en, ru, instead })
    })
}

fn usage_card(ui: &mut Ui, lib: &crate::library::Library, note: Usage) {
    ui.label(RichText::new(format!("Зачем? {}", note.why)).strong());
    crate::study::english(ui, lib, note.en, 18., None, false);
    ui.weak(note.ru);
    ui.add(egui::Label::new(format!("А если сказать {}", note.instead)).wrap());
}

fn examples(ui: &mut Ui, lib: &crate::library::Library, item: Situation) {
    let pairs: Vec<_> = include_str!("../assets/grammar-examples.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(tense, _)| *tense == item.tense)
        .filter_map(|(_, pair)| pair.split_once('\t'))
        .collect();
    if pairs.is_empty() {
        return;
    }
    let start = item.id.bytes().fold(0usize, |hash, b| {
        hash.wrapping_mul(31).wrapping_add(b as usize)
    });
    for (en, ru) in pairs.iter().cycle().skip(start % pairs.len()).take(2) {
        crate::study::english(ui, lib, en, 18., None, false);
        ui.weak(*ru);
    }
}
#[path = "grammar_statistics.rs"]
mod statistics;
pub use statistics::Statistics;

fn prompt_key(id: &str, reverse: bool) -> String {
    if reverse {
        format!("en-ru::{id}")
    } else {
        id.into()
    }
}
fn original_prompt(key: &str) -> (&str, bool) {
    key.strip_prefix("en-ru::")
        .map_or((key, false), |id| (id, true))
}
fn sentence_kind(item: Situation) -> usize {
    if item.answer.ends_with('?') {
        2
    } else if item
        .answer
        .split_whitespace()
        .any(|w| w == "not" || w == "never" || w.contains("n't") || w.contains("n’t"))
    {
        1
    } else {
        0
    }
}
const KINDS: [&str; 3] = ["Statements", "Negatives", "Questions"];
/// Topics beside the tenses: frequent patterns that Russian has no direct
/// equivalent for. Listed after the tenses, in grammar-usage.tsv order.
const CONSTRUCTIONS: [&str; 8] = [
    "Passive",
    "Gerund or infinitive",
    "Modal verbs",
    "Conditionals",
    "Used to",
    "Have something done",
    "There is / there are",
    "It is / it takes",
];
/// Contrast pairs: drills of both topics mixed, so the choice between them is
/// what is trained. The last four set a construction against the plain tense
/// one would say instead (I used to smoke ↔ I smoked).
const PAIRS: [&str; 10] = [
    "Present perfect ↔ Past simple",
    "Present simple ↔ Present continuous",
    "Past simple ↔ Past continuous",
    "Past perfect ↔ Past simple",
    "Future with will ↔ Be going to",
    "Present perfect ↔ Present perfect continuous",
    "Used to ↔ Past simple",
    "Passive ↔ Past simple",
    "Have something done ↔ Past simple",
    "There is / there are ↔ Present simple",
];
const ALL_TENSES: &str = "All tenses";
const ALL_CONSTRUCTIONS: &str = "All constructions";

/// Topics in the order of grammar-usage.tsv: tenses from simple to complex,
/// then the constructions.
fn topic_order() -> Vec<&'static str> {
    include_str!("../assets/grammar-usage.tsv")
        .lines()
        .filter_map(|line| line.split('\t').next())
        .collect()
}

#[derive(Default)]
pub struct Drill {
    queue: VecDeque<Situation>,
    available: Vec<Situation>,
    introduced: HashSet<&'static str>,
    focus: String,
    kind: usize,
    reverse: bool,
    core: bool,
    total: usize,
    completed: usize,
    retries: usize,
    scored: HashSet<&'static str>,
    revealed: bool,
    hint: bool,
    waiting: bool,
    rehearsal: bool,
    preview_for: (String, bool),
    preview_items: Vec<(Rating, String)>,
    preview_changes: u64,
    timed_for: String,
    started: Option<std::time::Instant>,
}

impl Drill {
    fn matches(&self, item: Situation) -> bool {
        let construction = CONSTRUCTIONS.contains(&item.tense);
        (match self.focus.as_str() {
            "" => true,
            ALL_TENSES => !construction,
            ALL_CONSTRUCTIONS => construction,
            focus => focus.split(" ↔ ").any(|t| t == item.tense),
        })
            && (self.kind == 0 || sentence_kind(item) + 1 == self.kind)
    }
    fn start(&mut self, db: &Connection, now: i64) -> Result<()> {
        let mut stmt=db.prepare("SELECT p.last_seen,s.due,s.schedule,random() FROM (SELECT ?1 AS prompt) i LEFT JOIN grammar_practice p USING(prompt) LEFT JOIN grammar_schedule s USING(prompt)")?;
        let mut due = Vec::new();
        let mut ahead = Vec::new();
        let mut pools = HashMap::<&str, Vec<(i64, i64, Situation)>>::new();
        let mut available = Vec::new();
        for item in bank(self.core).filter(|s| self.matches(*s)) {
            let key = prompt_key(item.id, self.reverse);
            let (seen, time, text, tie): (i64, Option<i64>, Option<String>, i64) =
                stmt.query_row([key], |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?.unwrap_or(0),
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                    ))
                })?;
            if let Some(at) = time.filter(|t| *t > now) {
                let learning = text
                    .as_deref()
                    .and_then(|v| serde_json::from_str::<Memory>(v).ok())
                    .is_some_and(|m| m.step < 2);
                if learning && at <= now + 1200 {
                    ahead.push((at, tie, item));
                }
                continue;
            }
            available.push(item);
            if let Some(time) = time {
                let step = text
                    .and_then(|v| serde_json::from_str::<Memory>(&v).ok())
                    .map_or(0, |m| m.step);
                due.push((u8::from(step >= 2), time, tie, item));
            } else {
                pools.entry(item.tense).or_default().push((seen, tie, item));
            }
        }
        due.sort_by_key(|r| (r.0, r.1, r.2));
        let mut round: Vec<Situation> = due.into_iter().take(6).map(|r| r.3).collect();
        let mut topics = Vec::new();
        for (topic, pool) in &mut pools {
            pool.sort_by_key(|r| (r.0, r.1));
            let difficulty: f64 = db
                .query_row(
                    "SELECT difficulty FROM grammar_skill WHERE tense=?",
                    [prompt_key(topic, self.reverse)],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0.35);
            let random: i64 = db.query_row("SELECT random()", [], |r| r.get(0))?;
            let u = ((random as u64 >> 11) + 1) as f64 / (1u64 << 53) as f64;
            topics.push((-u.ln() / (1. + 5. * difficulty), *topic, difficulty));
        }
        topics.sort_by(|a, b| a.0.total_cmp(&b.0));
        // The weakest practised tense always returns in the next round;
        // the remaining places stay a weighted random choice.
        if let Some(weakest) = topics.iter().enumerate()
            .filter(|(_, t)| t.2 > 0.35)
            .max_by(|a, b| a.1.2.total_cmp(&b.1.2))
            .map(|(i, _)| i)
        {
            let topic = topics.remove(weakest);
            topics.insert(0, topic);
        }
        // Pick topics independently of bank size, and balance sentence types.
        while round.len() < 6 {
            let before = round.len();
            for &(_, topic, _) in &topics {
                if round.len() == 6 {
                    break;
                }
                let pool = pools.get_mut(topic).unwrap();
                let next = pool
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| {
                        (
                            usize::from(sentence_kind(r.2) != round.len() % 3),
                            round
                                .iter()
                                .filter(|s| {
                                    s.tense == topic && sentence_kind(**s) == sentence_kind(r.2)
                                })
                                .count(),
                            round.iter().any(|s| s.family() == r.2.family()),
                            r.0,
                            r.1,
                        )
                    })
                    .map(|(i, _)| i);
                if let Some(i) = next {
                    round.push(pool.remove(i).2);
                }
            }
            if before == round.len() {
                break;
            }
        }
        if round.is_empty() {
            ahead.sort_by_key(|r| (r.0, r.1));
            round.extend(ahead.into_iter().take(6).map(|r| r.2));
            available.extend(round.iter().copied());
        }
        let focus = self.focus.clone();
        let kind = self.kind;
        let reverse = self.reverse;
        let core = self.core;
        *self = Self {
            focus,
            kind,
            reverse,
            core,
            available,
            introduced: round.iter().map(|s| s.id).collect(),
            waiting: round.is_empty(),
            total: round.len(),
            queue: round.into(),
            ..Default::default()
        };
        Ok(())
    }
    /// Browse eligible situations while retaining every admitted review in the round.
    fn swap(&mut self, direction: i8) {
        let Some(current) = self.queue.front().copied() else {
            return;
        };
        let indices: Vec<_> = self
            .queue
            .iter()
            .enumerate()
            .filter(|(_, s)| s.tense == current.tense)
            .map(|(i, _)| i)
            .collect();
        if indices.len() > 1 {
            let mut items: Vec<_> = indices.iter().map(|i| self.queue[*i]).collect();
            if direction < 0 {
                items.rotate_right(1);
            } else {
                items.rotate_left(1);
            }
            for (i, item) in indices.into_iter().zip(items) {
                self.queue[i] = item;
            }
        } else {
            let mut group: Vec<_> = self
                .available
                .iter()
                .copied()
                .filter(|s| s.tense == current.tense && !self.introduced.contains(s.id))
                .collect();
            group.sort_by_key(|s| s.id);
            let next = if direction < 0 {
                group.last()
            } else {
                group.first()
            };
            let Some(next) = next.copied() else {
                return;
            };
            self.queue.push_front(next);
            self.introduced.insert(next.id);
            self.total += 1;
        }
        self.revealed = false;
        self.hint = false;
        self.preview_for.0.clear();
        self.timed_for = self
            .queue
            .front()
            .map_or(String::new(), |s| s.id.to_owned());
        self.started = Some(std::time::Instant::now());
    }
    fn start_rehearsal(&mut self, db: &Connection) -> Result<()> {
        let mut choices = Vec::new();
        for item in bank(self.core).filter(|s| self.matches(*s)) {
            let tie: i64 = db.query_row("SELECT random()", [], |r| r.get(0))?;
            choices.push((tie, item));
        }
        choices.sort_by_key(|r| r.0);
        let round: Vec<_> = choices.into_iter().take(6).map(|r| r.1).collect();
        let focus = self.focus.clone();
        let kind = self.kind;
        let reverse = self.reverse;
        let core = self.core;
        *self = Self {
            focus,
            kind,
            reverse,
            core,
            rehearsal: true,
            total: round.len(),
            introduced: round.iter().map(|s| s.id).collect(),
            queue: round.into(),
            ..Default::default()
        };
        Ok(())
    }
    fn rate(&mut self, db: &Connection, rating: Rating) -> Result<()> {
        let item = *self.queue.front().context("No current situation")?;
        let key = prompt_key(item.id, self.reverse);
        let again = rating == Rating::Again;
        if self.rehearsal {
            self.queue.pop_front();
            if again {
                self.queue.push_back(item);
                self.retries += 1;
            } else {
                self.completed += 1;
            }
            self.revealed = false;
            self.hint = false;
            self.preview_for.0.clear();
            self.timed_for.clear();
            self.started = None;
            return Ok(());
        }
        let tx = db.unchecked_transaction()?;
        let now = Utc::now();
        tx.execute("INSERT INTO grammar_practice(prompt,attempts,last_seen) VALUES(?,1,?) ON CONFLICT(prompt) DO UPDATE SET attempts=attempts+1,last_seen=excluded.last_seen", params![key,now.timestamp()])?;
        let prior: Option<String> = tx
            .query_row(
                "SELECT schedule FROM grammar_schedule WHERE prompt=?",
                [&key],
                |r| r.get(0),
            )
            .optional()?;
        let weights = crate::library::load_weights(db);
        let fsrs = crate::library::scheduler(&weights);
        let state = match prior.as_deref().map(serde_json::from_str::<Memory>) {
            None => None,
            Some(Ok(memory)) => Some(memory),
            Some(Err(_)) => {
                let rows: Vec<(String, i64, bool)> = tx
                    .prepare(
                        "SELECT rating,reviewed,CASE WHEN coalesce(json_extract(log,'$.scheduler_version'),0)<2 THEN coalesce(json_extract(log,'$.hint_used'),0) ELSE 0 END FROM grammar_reviews WHERE prompt=? ORDER BY reviewed,id",
                    )?
                    .query_map([&key], |r| {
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
                Some(crate::library::rebuild_memory(&fsrs, 0.9, &history, &key).0)
            }
        };
        let seed = format!("{}:{}:{rating:?}", key, now.timestamp());
        let (memory, due, mut log) =
            crate::library::schedule_review(&fsrs, state, now, rating, self.hint, 0.9, &seed)?;
        tx.execute(
            "INSERT INTO grammar_schedule(prompt,schedule,due) VALUES(?,?,?)
            ON CONFLICT(prompt) DO UPDATE SET schedule=excluded.schedule,due=excluded.due",
            params![key, serde_json::to_string(&memory)?, due],
        )?;
        let previous_ms: i64 = tx.query_row("SELECT coalesce(max(coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000)),0) FROM grammar_reviews WHERE prompt=?", [&key], |r| r.get(0))?;
        log["reverse"] = self.reverse.into();
        log["reviewed_ms"] = now.timestamp_millis().max(previous_ms + 1).into();
        if let Some(start) = self.started {
            log["duration_ms"] = (start.elapsed().as_millis().min(60_000) as u64).into();
        }
        // An immediate retry still schedules the phrase, but the tense score
        // measures the first attempt at each situation in this round.
        if self.core {
            log["core"] = true.into();
        } else if !self.scored.contains(item.id) {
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
            log["topic"] = prompt_key(item.tense, self.reverse).into();
            log["reverse"] = self.reverse.into();
            log["skill_signal"] = signal.into();
            tx.execute("INSERT INTO grammar_skill(tense,difficulty) VALUES(?1,0.75*0.35+0.25*?2) ON CONFLICT(tense) DO UPDATE SET difficulty=0.75*difficulty+0.25*?2",params![prompt_key(item.tense,self.reverse),signal])?;
        }
        tx.execute(
            "INSERT INTO grammar_reviews(id,prompt,rating,reviewed,due,log)
            VALUES(lower(hex(randomblob(16))),?,?,?,?,?)",
            params![
                key,
                format!("{rating:?}"),
                now.timestamp(),
                due,
                serde_json::to_string(&log)?
            ],
        )?;
        tx.commit()?;
        self.scored.insert(item.id);
        self.queue.pop_front();
        self.preview_for.0.clear();
        self.timed_for.clear();
        self.started = None;
        if again {
            self.retries += 1;
        }
        if memory.step < 2 {
            self.queue.push_back(item);
        } else {
            self.completed += 1;
        }
        self.revealed = false;
        self.hint = false;
        Ok(())
    }

    fn ready_front(&mut self, db: &Connection, now: i64) -> Result<bool> {
        if self.rehearsal {
            return Ok(!self.queue.is_empty());
        }
        if self
            .queue
            .front()
            .is_some_and(|item| item.id == self.timed_for)
        {
            return Ok(true);
        }
        let mut ready = Vec::new();
        let mut ahead = Vec::new();
        for (i, item) in self.queue.iter().enumerate() {
            let key = prompt_key(item.id, self.reverse);
            let stored: Option<(String, i64)> = db
                .query_row(
                    "SELECT schedule,due FROM grammar_schedule WHERE prompt=?",
                    [&key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((text, due)) = stored {
                let memory: Memory = serde_json::from_str(&text)?;
                if due <= now {
                    ready.push((u8::from(memory.step >= 2), due, i));
                } else if memory.step < 2 && due <= now + 1200 {
                    ahead.push((due, i));
                }
            } else {
                ready.push((2, 0, i));
            }
        }
        ready.sort();
        ahead.sort();
        let selected = ready
            .first()
            .map(|x| x.2)
            .or_else(|| ahead.first().map(|x| x.1));
        if let Some(i) = selected {
            if i != 0 {
                let item = self.queue.remove(i).unwrap();
                self.queue.push_front(item);
                self.hide_answer();
            }
            Ok(true)
        } else {
            Ok(false)
        }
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
        if self.reverse != reverse {
            let focus = self.focus.clone();
            let kind = self.kind;
            let core = self.core;
            *self = Self {
                focus,
                kind,
                reverse,
                core,
                ..Default::default()
            };
        }
        let previous = (self.focus.clone(), self.kind, self.core);
        egui::ComboBox::from_id_salt("grammar-set")
            .selected_text(if self.core {
                "Base · 3 per tense"
            } else {
                "Full drills"
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.core, true, "Base · 3 key examples per tense");
                ui.selectable_value(&mut self.core, false, "Full drills");
            });
        // The base set starts with statements only: get the point of each tense
        // first, then add negatives and questions from the sentence-type list.
        if self.core != previous.2 {
            self.kind = usize::from(self.core);
        }
        let present: HashSet<_> = situations().map(|s| s.tense).collect();
        let topics: Vec<_> = topic_order()
            .into_iter()
            .filter(|topic| present.contains(topic))
            .collect();
        egui::ComboBox::from_id_salt("grammar-focus")
            // 23 topics and 6 pairs: show most of the list without scrolling.
            .height(ui.ctx().content_rect().height() * 0.7)
            .selected_text(if self.focus.is_empty() {
                "Mixed practice"
            } else {
                &self.focus
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut self.focus,
                    String::new(),
                    "Mixed practice · due reviews first",
                );
                ui.selectable_value(&mut self.focus, ALL_TENSES.into(), ALL_TENSES);
                ui.selectable_value(&mut self.focus, ALL_CONSTRUCTIONS.into(), ALL_CONSTRUCTIONS);
                ui.separator();
                for topic in topics.iter().filter(|t| !CONSTRUCTIONS.contains(t)) {
                    ui.selectable_value(&mut self.focus, topic.to_string(), *topic);
                }
                ui.separator();
                ui.weak("Constructions");
                for topic in topics.iter().filter(|t| CONSTRUCTIONS.contains(t)) {
                    ui.selectable_value(&mut self.focus, topic.to_string(), *topic);
                }
                ui.separator();
                for pair in PAIRS {
                    ui.selectable_value(&mut self.focus, pair.into(), pair);
                }
            });
        egui::ComboBox::from_id_salt("grammar-kind")
            .selected_text(if self.kind == 0 {
                "All sentence types"
            } else {
                KINDS[self.kind - 1]
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.kind, 0, "All sentence types");
                for (i, label) in KINDS.iter().enumerate() {
                    ui.selectable_value(&mut self.kind, i + 1, *label);
                }
            });
        if previous != (self.focus.clone(), self.kind, self.core) {
            self.start(db, Utc::now().timestamp())?;
        }

        if let Some(note) = usage_note(&self.focus) {
            egui::CollapsingHeader::new("Rule reference · counts as a hint").show(ui, |ui| {
                usage_card(ui, lib, note);
                self.hint = true;
            });
        }
        let ready = self.ready_front(db, Utc::now().timestamp())?;
        let Some(item) = self.queue.front().copied().filter(|_| ready) else {
            if !self.queue.is_empty() {
                ui.heading("Waiting for the next learning step");
                return Ok(());
            } else if self.waiting {
                ui.heading("You’re up to date for this selection");
                ui.weak(
                    "Choose another topic or sentence type, or return when the next review is due.",
                );
            } else if self.total == 0 {
                ui.heading("What would you say?");
                ui.label(if reverse {
                    "Read the English line, then say it in Russian."
                } else {
                    "Read the Russian line and say it in English."
                });
            } else {
                ui.heading("Round complete");
                design::stats_table(
                    ui,
                    "drill-result",
                    &[
                        ("Completed", self.completed.to_string()),
                        ("Retries", self.retries.to_string()),
                    ],
                );
            }
            if self.waiting
                && !self.focus.is_empty()
                && ui.button("Extra drill · keep review intervals").clicked()
            {
                self.start_rehearsal(db)?;
                return Ok(());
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
        if self.core {
            ui.weak(if self.kind == 1 {
                "Base: statements first. Add negatives and questions in the sentence-type list, then switch to Full drills."
            } else {
                "Base: learn these key examples first, then switch to Full drills."
            });
        }
        if self.rehearsal {
            ui.weak("Extra drill: practise freely. These answers do not change review intervals or count as independent recall evidence.");
        }
        design::stats_table(
            ui,
            "drill-progress",
            &[
                ("Completed", format!("{} / {}", self.completed, self.total)),
                (
                    "Remaining",
                    self.total.saturating_sub(self.completed).to_string(),
                ),
            ],
        );
        if self.timed_for != item.id {
            self.timed_for = item.id.to_owned();
            self.started = Some(std::time::Instant::now());
        }
        let height = (ui.available_height() - 110.).max(80.);
        egui::ScrollArea::vertical()
            .id_salt(item.id)
            .max_height(height)
            .show(ui, |ui| {
                design::surface(ui).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if reverse {
                                "Say it in Russian"
                            } else {
                                "Say it in English"
                            })
                            .color(design::accent(ui)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            // Painted arrows: the interface font has no arrow glyphs.
                            for (direction, tooltip) in [(1i8, "Next situation"), (-1, "Previous situation")] {
                                let response = ui
                                    .add_sized([28., 24.], egui::Button::new(""))
                                    .on_hover_text(tooltip);
                                let center = response.rect.center();
                                let dx = direction as f32;
                                let stroke = egui::Stroke::new(1.6, ui.style().interact(&response).fg_stroke.color);
                                ui.painter().line_segment([center - egui::vec2(6., 0.), center + egui::vec2(6., 0.)], stroke);
                                ui.painter().line(
                                    vec![center + egui::vec2(dx * 2., -4.), center + egui::vec2(dx * 6., 0.), center + egui::vec2(dx * 2., 4.)],
                                    stroke,
                                );
                                if response.clicked() {
                                    self.swap(direction);
                                }
                            }
                        });
                    });
                    if !reverse {
                        // The point the speaker wants to make; the tense is left to guess.
                        ui.label(
                            RichText::new(format!("Смысл: {}", item.scene))
                                .size(16.)
                                .italics()
                                .color(design::accent(ui)),
                        );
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
                                RichText::new(format!("{} — зачем", item.tense))
                                    .size(14.)
                                    .color(design::accent(ui)),
                            );
                            usage_card(ui, lib, note);
                            ui.separator();
                        }
                        ui.small(format!("More examples · {}", item.tense));
                        examples(ui, lib, item);
                    });
                }
            });
        ui.add_space(8.);
        if self.revealed && self.rehearsal {
            if let Some(rating) = design::rating_buttons(ui) {
                self.rate(db, rating)?;
            }
        } else if self.revealed {
            if self.preview_for != (item.id.to_owned(), self.hint)
                || self.preview_changes != db.total_changes()
            {
                self.preview_changes = db.total_changes();
                self.preview_for = (item.id.to_owned(), self.hint);
                let hinted = self.hint;
                let weights = crate::library::load_weights(db);
                let fsrs = crate::library::scheduler(&weights);
                let state: Option<Memory> = db
                    .query_row(
                        "SELECT schedule FROM grammar_schedule WHERE prompt=?",
                        [prompt_key(item.id, self.reverse)],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten()
                    .and_then(|s: String| serde_json::from_str(&s).ok());
                self.preview_items = match crate::library::preview_intervals(
                    &fsrs,
                    state,
                    Utc::now(),
                    0.9,
                    hinted,
                ) {
                    Ok(intervals) => [Rating::Again, Rating::Hard, Rating::Good, Rating::Easy]
                        .into_iter()
                        .zip(intervals)
                        .map(|(r, secs)| (r, design::interval_text(secs)))
                        .collect::<Vec<_>>(),
                    Err(_) => vec![],
                };
            }
            if self.preview_items.is_empty() {
                if let Some(rating) = design::rating_buttons(ui) {
                    self.rate(db, rating)?;
                }
            } else if let Some(rating) = design::rating_buttons_intervals(ui, &self.preview_items) {
                self.rate(db, rating)?;
            }
            ui.weak("Again — не вспомнил · Hard — правильный ответ с трудом.");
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
    fn swap_cycles_same_tense_situations() {
        let first = situations().next().unwrap();
        let all: HashSet<_> = situations()
            .filter(|s| s.tense == first.tense)
            .map(|s| s.id)
            .collect();
        assert!(!all.is_empty());
        let mut drill = Drill {
            queue: situations().filter(|s| s.tense == first.tense).collect(),
            ..Default::default()
        };
        let mut seen = HashSet::new();
        seen.insert(first.id);
        let mut previous = first.id;
        for _ in 0..all.len() + 5 {
            drill.swap(1);
            let current = drill.queue.front().unwrap();
            assert_eq!(current.tense, first.tense);
            assert_ne!(current.id, previous, "swap must change the situation");
            previous = current.id;
            seen.insert(current.id);
            assert!(!drill.revealed && !drill.hint);
        }
        assert_eq!(seen, all);
    }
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
                usage_note(topic).is_some_and(|n| [n.why, n.en, n.ru, n.instead].iter().all(|s| !s.trim().is_empty())),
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
    fn constructions_follow_the_tenses_and_have_their_own_mixed_choice() {
        let order = topic_order();
        let first = order.iter().position(|t| CONSTRUCTIONS.contains(t)).unwrap();
        assert!(order[first..].iter().all(|t| CONSTRUCTIONS.contains(t)));
        assert!(CONSTRUCTIONS.iter().all(|c| order.contains(c)));
        let pick = |focus: &str| {
            let drill = Drill { focus: focus.into(), ..Default::default() };
            situations().filter(|s| drill.matches(*s)).map(|s| s.tense).collect::<HashSet<_>>()
        };
        let (tenses, constructions) = (pick(ALL_TENSES), pick(ALL_CONSTRUCTIONS));
        assert_eq!(constructions, CONSTRUCTIONS.into_iter().collect());
        assert_eq!(tenses.len(), 15);
        assert!(tenses.is_disjoint(&constructions));
        for pair in PAIRS {
            assert_eq!(pick(pair).len(), 2, "{pair}");
        }
    }
    #[test]
    fn base_set_has_one_of_each_kind_per_tense_and_leaves_tense_score_alone() -> Result<()> {
        let full: HashSet<_> = situations().map(|s| s.id).collect();
        let tenses: HashSet<_> = situations().map(|s| s.tense).collect();
        for tense in &tenses {
            let mut kinds: Vec<_> = bank(true)
                .filter(|s| s.tense == *tense)
                .map(sentence_kind)
                .collect();
            kinds.sort();
            assert_eq!(kinds, [0, 1, 2], "{tense}");
        }
        assert!(bank(true).all(|s| tenses.contains(s.tense) && !full.contains(s.id)));
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        let mut drill = Drill {
            core: true,
            ..Default::default()
        };
        drill.start(&db, Utc::now().timestamp())?;
        assert!(drill.queue.iter().all(|s| s.id.starts_with("core-")));
        drill.revealed = true;
        drill.rate(&db, Rating::Again)?;
        let skills: i64 = db.query_row("SELECT count(*) FROM grammar_skill", [], |r| r.get(0))?;
        assert_eq!(skills, 0);
        Ok(())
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
            assert_eq!(drill.completed, usize::from(rating == Rating::Easy));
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
    fn drill_buttons_always_offer_four_grades_with_intervals() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-drill-ui-{}", std::process::id()));
        let lib = crate::library::Library::open(&root)?;
        let mut drill = Drill::default();
        drill.start(&lib.db, chrono::Utc::now().timestamp())?;
        assert!(!drill.queue.is_empty());
        drill.revealed = true;
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            drill.show(ui, &lib, false).unwrap();
        });
        out.textures_delta.clear();
        assert_eq!(drill.preview_items.len(), 4);
        let labels: Vec<String> = drill
            .preview_items
            .iter()
            .map(|(r, text)| format!("{r:?} · {text}"))
            .collect();
        assert_eq!(
            labels,
            ["Again · 1m", "Hard · 6m", "Good · 10m", "Easy · 8d"]
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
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
        assert!(hinted && due > reviewed && (330..413).contains(&(due - reviewed)));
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
        assert_eq!(drill.queue.back().unwrap().id, first);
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
            3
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
