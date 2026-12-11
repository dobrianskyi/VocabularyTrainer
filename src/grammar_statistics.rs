//! Directional topic coverage, independent recall evidence and sentence-type breakdown.
use super::{CONSTRUCTIONS, KINDS, bank, original_prompt, prompt_key, sentence_kind, situations, topic_order};
use crate::{
    design,
    library::{Memory, Rating, load_weights, rating_label, scheduler, study_day},
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use eframe::egui::{self, Ui};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default)]
struct Counts {
    total: usize,
    seen: usize,
    confirmed: usize,
    learning: usize,
    pub(super) due: usize,
    pub(super) ratings: [i64; 4],
}
impl Counts {
    fn merge(&mut self, other: &Self) {
        self.total += other.total;
        self.seen += other.seen;
        self.confirmed += other.confirmed;
        self.learning += other.learning;
        self.due += other.due;
        for (a, b) in self.ratings.iter_mut().zip(other.ratings) {
            *a += b;
        }
    }
}
#[derive(Default)]
pub(super) struct TopicStats {
    types: [Counts; 3],
    pub(super) attempts: i64,
    pub(super) ratings: [i64; 4],
    pub(super) due: Vec<i64>,
}
#[derive(Default)]
struct Evidence {
    days: HashSet<chrono::NaiveDate>,
    last_pass: bool,
}
#[derive(Default)]
pub struct Statistics {
    pub(super) topics: BTreeMap<&'static str, TopicStats>,
    pub(super) rated_today: i64,
    pub(super) hints_today: i64,
    /// Base set (three key examples per topic): (seen, total).
    base: (usize, usize),
    pub(super) focus: Option<String>,
    reverse: bool,
}
impl Statistics {
    pub fn load(db: &Connection) -> Result<Self> {
        let reverse: bool = db.query_row(
            "SELECT reverse FROM presentation_settings WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        let mut stats = Self {
            reverse,
            ..Default::default()
        };
        let mut evidence = HashMap::<String, Evidence>::new();
        let mut ratings = HashMap::<String, [i64; 4]>::new();
        let now = Utc::now();
        let mut stmt=db.prepare("SELECT prompt,rating,reviewed,log FROM grammar_reviews ORDER BY reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),rowid,id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (key, label, time, log) = row?;
            if original_prompt(&key).1 != reverse || time > now.timestamp() {
                continue;
            }
            let Some(at) = DateTime::from_timestamp(time, 0) else {
                continue;
            };
            let mut grade = rating_label(&label)?;
            let details: serde_json::Value = serde_json::from_str(&log)?;
            let hinted = details["hint_used"] == true;
            // Same rule as the word statistics and FSRS: an old hinted pass is Hard.
            if hinted && grade != Rating::Again && details["scheduler_version"].as_u64().unwrap_or(0) < 2 {
                grade = Rating::Hard;
            }
            ratings.entry(key.clone()).or_default()[grade.number() as usize - 1] += 1;
            if study_day(at) == study_day(now) {
                stats.rated_today += 1;
                if hinted {
                    stats.hints_today += 1;
                }
            }
            let e = evidence.entry(key).or_default();
            if grade == Rating::Again {
                e.days.clear();
                e.last_pass = false;
            } else if !hinted && details["reverse"].is_boolean() {
                e.days.insert(study_day(at));
                e.last_pass = true;
            } else {
                e.last_pass = false;
            }
        }
        let fsrs = scheduler(&load_weights(db));
        let mut stmt=db.prepare("SELECT p.attempts,s.schedule,s.due FROM grammar_practice p LEFT JOIN grammar_schedule s USING(prompt) WHERE prompt=?")?;
        for item in situations() {
            let topic = stats.topics.entry(item.tense).or_default();
            let counts = &mut topic.types[sentence_kind(item)];
            counts.total += 1;
            let key = prompt_key(item.id, reverse);
            let state: Option<(i64, Option<String>, Option<i64>)> = stmt
                .query_row([&key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let Some((attempts, text, due)) = state else {
                continue;
            };
            if attempts > 0 {
                counts.seen += 1;
            }
            topic.attempts += attempts;
            if let Some(at) = due {
                topic.due.push(at);
                if at <= now.timestamp() {
                    counts.due += 1;
                }
            }
            let item_ratings = ratings.get(&key).copied().unwrap_or_default();
            for (a, b) in counts.ratings.iter_mut().zip(item_ratings) {
                *a += b;
            }
            for (a, b) in topic.ratings.iter_mut().zip(item_ratings) {
                *a += b;
            }
            let memory = text.and_then(|s| serde_json::from_str::<Memory>(&s).ok());
            let independent = evidence
                .get(&key)
                .is_some_and(|e| e.last_pass && e.days.len() >= 2);
            let confirmed = memory
                .filter(|m| independent && m.step >= 2 && !m.relearning)
                .and_then(|m| m.last_review.map(|at| (m, at)))
                .is_some_and(|(m, at)| {
                    at <= now.timestamp()
                        && fsrs.current_retrievability(
                            fsrs::MemoryState {
                                stability: m.stability,
                                difficulty: m.difficulty,
                                stability_fast: m.stability_fast,
                            },
                            (now.timestamp() - at) as f32 / 86400.,
                        ) >= 0.9 - 1e-6
                });
            if confirmed {
                counts.confirmed += 1;
            } else if attempts > 0 {
                counts.learning += 1;
            }
        }
        for item in bank(true) {
            let attempts: i64 = stmt
                .query_row([prompt_key(item.id, reverse)], |r| r.get(0))
                .optional()?
                .unwrap_or(0);
            stats.base.0 += usize::from(attempts > 0);
            stats.base.1 += 1;
        }
        let prefix = if reverse { "en-ru::%" } else { "%" };
        stats.focus=db.query_row("SELECT tense FROM grammar_skill WHERE difficulty>0.35 AND tense LIKE ? AND (?=1 OR tense NOT LIKE 'en-ru::%') ORDER BY difficulty DESC,tense LIMIT 1",rusqlite::params![prefix,reverse],|r|r.get::<_,String>(0)).optional()?.map(|k|original_prompt(&k).0.to_owned());
        Ok(stats)
    }
    pub fn show(&self, ui: &mut Ui) {
        ui.heading(if self.reverse {
            "Understanding · English to Russian"
        } else {
            "Production · Russian to English"
        });
        design::stats_table(
            ui,
            "tense-summary",
            &[
                ("Rated today", self.rated_today.to_string()),
                ("Base set seen", format!("{} / {}", self.base.0, self.base.1)),
                (
                    "Needs practice",
                    self.focus.clone().unwrap_or_else(|| "—".into()),
                ),
            ],
        );
        ui.weak("Coverage is per situation and direction. Confirmed now requires successful unhinted recall on two separate study days since the last Again, completed learning steps and at least 90% predicted recall. Repeated answers in one session do not establish mastery of a tense.");
        ui.weak("Historical practice from before directions were separated remains on the Russian to English side; its original direction cannot be recovered reliably.");
        egui::ScrollArea::vertical()
            .id_salt("tense-statistics")
            .show(ui, |ui| {
                // Tenses first, then the constructions, in the order of the topic list.
                for (group, constructions) in [("Tenses", false), ("Constructions", true)] {
                    let topics: Vec<_> = topic_order()
                        .into_iter()
                        .filter(|t| CONSTRUCTIONS.contains(t) == constructions)
                        .filter_map(|t| Some((t, self.topics.get(t)?)))
                        .collect();
                    let mut total = Counts::default();
                    for (_, stats) in &topics {
                        for c in &stats.types {
                            total.merge(c);
                        }
                    }
                    ui.add_space(8.);
                    ui.strong(format!(
                        "{group} · {} / {} seen · {} confirmed",
                        total.seen, total.total, total.confirmed
                    ));
                    for (topic, stats) in topics {
                        let mut all = Counts::default();
                        for c in &stats.types {
                            all.merge(c);
                        }
                        egui::CollapsingHeader::new(format!(
                            "{topic} · {} / {} seen · {} confirmed · {} due",
                            all.seen, all.total, all.confirmed, all.due
                        ))
                        .show(ui, |ui| {
                            design::stats_table(
                                ui,
                                &format!("topic-{topic}"),
                                &[
                                    ("Rated attempts", stats.attempts.to_string()),
                                    (
                                        "Still learning / needs consolidation",
                                        all.learning.to_string(),
                                    ),
                                    ("Not introduced", (all.total - all.seen).to_string()),
                                ],
                            );
                            egui::Grid::new(("tense-types", topic))
                                .striped(true)
                                .show(ui, |ui| {
                                    for h in
                                        ["Type", "Seen / total", "Confirmed", "Due", "Again / rated"]
                                    {
                                        ui.strong(h);
                                    }
                                    ui.end_row();
                                    for (label, c) in KINDS.iter().zip(&stats.types) {
                                        ui.label(*label);
                                        ui.label(format!("{} / {}", c.seen, c.total));
                                        ui.label(c.confirmed.to_string());
                                        ui.label(c.due.to_string());
                                        ui.label(format!(
                                            "{} / {}",
                                            c.ratings[0],
                                            c.ratings.iter().sum::<i64>()
                                        ));
                                        ui.end_row();
                                    }
                                });
                        });
                    }
                }
            });
    }
}
