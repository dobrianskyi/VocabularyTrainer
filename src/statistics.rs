//! Statistics use Anki's revlog definitions: one review is one answer,
//! mature means the previous interval is at least 21 days. Sources and
//! historical-data limits are documented in docs/anki-compatibility.md.
use crate::library::{
    Library, Memory, Rating, day_start, load_weights, rating_label, scheduler, study_day,
};
use anyhow::Result;
use chrono::{DateTime, Local, Timelike, Utc};
use eframe::egui::{self, Color32, Ui};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Scope {
    Forward,
    Reverse,
    #[default]
    All,
    Grammar,
}
impl Scope {
    fn accepts(self, reverse: bool) -> bool {
        self == Self::All
            || (self == Self::Forward && !reverse)
            || (self == Self::Reverse && reverse)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReviewKind {
    Learning,
    Review,
    Relearning,
}
#[derive(Clone, Debug)]
pub(crate) struct ReviewEvent {
    pub key: String,
    pub at: i64,
    pub rating: Rating,
    pub kind: ReviewKind,
    pub previous_interval: i64,
    pub interval: i64,
    pub duration_ms: Option<u64>,
    pub first: bool,
    pub inferred: bool,
}
impl ReviewEvent {
    pub fn retention_eligible(&self) -> bool {
        // As in Anki: only answers to review cards. A learning step stretched
        // past the 04:00 rollover is still learning, not a 1-day review.
        self.kind == ReviewKind::Review
    }
    fn bucket(&self) -> usize {
        if self.kind != ReviewKind::Review {
            0
        } else if self.previous_interval < 21 * 86400 {
            1
        } else {
            2
        }
    }
    fn date(&self) -> chrono::NaiveDate {
        study_day(DateTime::from_timestamp(self.at, 0).unwrap())
    }
}

/// Legacy rows are never rewritten: immutable sync review IDs must retain their
/// original payload. Normalize their effective Hard grade while reading them.
/// Missing review-kind metadata is inferred from prior due intervals, not from
/// the card's current state, which would misclassify its entire past.
pub(crate) fn review_events(db: &Connection, scope: Scope) -> Result<Vec<ReviewEvent>> {
    review_events_filtered(db, scope, None)
}
/// Lapses per card and direction ("card:0"/"card:1"), with the same review
/// types as Card information (legacy types inferred from history).
pub(crate) fn lapses_by_key(db: &Connection) -> Result<HashMap<String, i64>> {
    let mut lapses = HashMap::new();
    for e in review_events(db, Scope::All)? {
        if e.kind == ReviewKind::Review && e.rating == Rating::Again {
            *lapses.entry(e.key).or_default() += 1;
        }
    }
    Ok(lapses)
}
fn review_events_filtered(
    db: &Connection,
    scope: Scope,
    card: Option<&str>,
) -> Result<Vec<ReviewEvent>> {
    let sql = if scope == Scope::Grammar {
        "SELECT prompt,0,rating,reviewed,due,log FROM grammar_reviews WHERE (?1 IS NULL OR prompt=?1) ORDER BY prompt,reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),id"
    } else {
        "SELECT card,reverse,rating,reviewed,due,log FROM word_history WHERE (?1 IS NULL OR card=?1) ORDER BY card,reverse,reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),id"
    };
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query([card])?;
    let mut previous: HashMap<String, (i64, bool, Rating)> = HashMap::new();
    let mut events = Vec::new();
    while let Some(row) = rows.next()? {
        let reverse = row.get::<_, bool>(1)?;
        if scope != Scope::Grammar && !scope.accepts(reverse) {
            continue;
        }
        let key = format!("{}:{}", row.get::<_, String>(0)?, u8::from(reverse));
        let mut rating = rating_label(&row.get::<_, String>(2)?)?;
        let at: i64 = row.get(3)?;
        let due: i64 = row.get(4)?;
        let details: serde_json::Value = serde_json::from_str(&row.get::<_, String>(5)?)?;
        let legacy = details["scheduler_version"].as_u64().unwrap_or(0) < 2;
        if legacy && details["hint_used"] == true && rating != Rating::Again {
            rating = Rating::Hard;
        }
        let prior = previous.get(&key);
        let first = prior.is_none();
        let previous_interval = details["previous_interval_secs"]
            .as_i64()
            .unwrap_or_else(|| prior.map_or(60, |p| p.0));
        let kind = match details["review_kind"].as_str() {
            Some("learning") => ReviewKind::Learning,
            Some("relearning") => ReviewKind::Relearning,
            Some("review") => ReviewKind::Review,
            _ => {
                if prior.is_some_and(|p| p.1)
                    && prior.is_some_and(|p| p.2 == Rating::Again || p.0 < 86400)
                {
                    ReviewKind::Relearning
                } else if prior.is_some_and(|p| p.0 >= 86400) {
                    ReviewKind::Review
                } else {
                    ReviewKind::Learning
                }
            }
        };
        let interval = details["interval_secs"]
            .as_i64()
            .unwrap_or((due - at).max(0));
        previous.insert(
            key.clone(),
            (
                interval,
                prior.is_some_and(|p| p.1) || interval >= 86400,
                rating,
            ),
        );
        events.push(ReviewEvent {
            key,
            at,
            rating,
            kind,
            previous_interval,
            interval,
            duration_ms: details["duration_ms"].as_u64(),
            first,
            inferred: legacy,
        });
    }
    events.sort_by_key(|e| e.at);
    Ok(events)
}

#[derive(Default, Debug)]
struct Totals {
    answers: u64,
    again: u64,
    kinds: [u64; 4],
    unique: HashSet<String>,
    millis: u64,
    timed: u64,
    mature: [u64; 2],
}
impl Totals {
    fn add(&mut self, e: &ReviewEvent) {
        self.answers += 1;
        self.again += u64::from(e.rating == Rating::Again);
        self.unique.insert(e.key.clone());
        let kind = match e.kind {
            ReviewKind::Learning => 0,
            ReviewKind::Relearning => 3,
            ReviewKind::Review if e.previous_interval >= 21 * 86400 => 2,
            ReviewKind::Review => 1,
        };
        self.kinds[kind] += 1;
        if e.previous_interval >= 21 * 86400 {
            self.mature[usize::from(e.rating != Rating::Again)] += 1;
        }
        if let Some(ms) = e.duration_ms {
            self.millis += ms;
            self.timed += 1;
        }
    }
}
#[derive(Default, Debug)]
struct Retention {
    young: [u64; 2],
    mature: [u64; 2],
}
impl Retention {
    fn add(&mut self, e: &ReviewEvent) {
        if !e.retention_eligible() {
            return;
        }
        let counts = if e.previous_interval >= 21 * 86400 {
            &mut self.mature
        } else {
            &mut self.young
        };
        counts[usize::from(e.rating != Rating::Again)] += 1;
    }
}
#[derive(Default)]
struct Snapshot {
    today: Totals,
    total: Totals,
    reviews: BTreeMap<String, [u64; 4]>,
    times: BTreeMap<String, [u64; 4]>,
    future: BTreeMap<String, [u64; 4]>,
    introduced: BTreeMap<String, [u64; 4]>,
    added: BTreeMap<String, [u64; 4]>,
    counts: [u64; 6], // New, Learning, Relearning, Young, Mature, Suspended
    buttons: [[u64; 4]; 3],
    retention: Vec<(&'static str, Retention)>,
    hours: [[u64; 2]; 24],
    intervals: BTreeMap<String, [u64; 4]>,
    stability: BTreeMap<String, [u64; 4]>,
    difficulty: BTreeMap<String, [u64; 4]>,
    retrievability: BTreeMap<String, [u64; 4]>,
    daily_load: f64,
    knowledge: f64,
    retrievability_total: f64,
    reviewed_cards: u64,
    inferred: u64,
    missing_creation: u64,
    overdue: u64,
}
fn percent(passed: u64, total: u64) -> String {
    if total == 0 {
        "—".into()
    } else {
        format!("{:.1}%", 100.0 * passed as f64 / total as f64)
    }
}
fn distribution(map: &mut BTreeMap<String, [u64; 4]>, value: f32, width: u32) {
    let bucket = (value.max(0.0) as u32 / width) * width;
    let label = format!("{bucket:05}–{:05}", bucket + width - 1);
    map.entry(label).or_default()[0] += 1;
}
impl Snapshot {
    fn load(db: &Connection, scope: Scope, days: u32, now: DateTime<Utc>) -> Result<Self> {
        let mut s = Self::default();
        let today = study_day(now);
        let cutoff = if days == 0 {
            chrono::NaiveDate::MIN
        } else {
            today - chrono::Duration::days(days as i64 - 1)
        };
        s.retention = ["Today", "Yesterday", "Week", "Month", "Year", "All time"]
            .into_iter()
            .map(|name| (name, Retention::default()))
            .collect();
        let events = review_events(db, scope)?;
        for e in &events {
            if e.at > now.timestamp() {
                continue;
            }
            let date = e.date();
            if date == today {
                s.today.add(e);
            }
            let age = (today - date).num_days();
            for (i, (_, r)) in s.retention.iter_mut().enumerate() {
                if match i {
                    0 => age == 0,
                    1 => age == 1,
                    2 => age < 7,
                    3 => age < 30,
                    4 => age < 365,
                    _ => true,
                } {
                    r.add(e);
                }
            }
            if date < cutoff {
                continue;
            }
            s.total.add(e);
            s.inferred += u64::from(e.inferred);
            let label = date.to_string();
            let kind = match e.kind {
                ReviewKind::Learning => 0,
                ReviewKind::Relearning => 3,
                ReviewKind::Review => e.bucket(),
            };
            s.reviews.entry(label.clone()).or_default()[kind] += 1;
            if let Some(ms) = e.duration_ms {
                s.times.entry(label.clone()).or_default()[kind] += ms;
            }
            if e.first {
                s.introduced.entry(label).or_default()[0] += 1;
            }
            s.buttons[e.bucket()][e.rating.number() as usize - 1] += 1;
            let hour = DateTime::from_timestamp(e.at, 0)
                .unwrap()
                .with_timezone(&Local)
                .hour() as usize;
            s.hours[hour][usize::from(e.rating != Rating::Again)] += 1;
        }
        let sql = if scope == Scope::Grammar {
            "SELECT p.prompt,0,coalesce(s.schedule,'{}'),coalesce(s.due,0),0,p.attempts,NULL FROM grammar_practice p LEFT JOIN grammar_schedule s USING(prompt)"
        } else {
            "SELECT c.id,d.reverse,CASE WHEN d.reverse THEN coalesce(b.schedule,'{}') ELSE c.schedule END,
             CASE WHEN d.reverse THEN coalesce(b.due,0) ELSE c.due END,c.priority,
             CASE WHEN d.reverse THEN coalesce(b.reviews,0) ELSE c.reviews END,json_extract(c.schedule,'$.created_at')
             FROM cards c CROSS JOIN (SELECT 0 AS reverse UNION ALL SELECT 1) d LEFT JOIN reverse_study b ON b.card=c.id"
        };
        let fsrs = scheduler(&load_weights(db));
        let mut stmt = db.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let reverse: bool = row.get(1)?;
            if scope != Scope::Grammar && !scope.accepts(reverse) {
                continue;
            }
            let memory: Memory =
                serde_json::from_str(&row.get::<_, String>(2)?).unwrap_or_default();
            let due: i64 = row.get(3)?;
            let paused = row.get::<_, i8>(4)? < 0;
            let reviewed = row.get::<_, i64>(5)? > 0;
            let kind = if paused {
                5
            } else if !reviewed {
                0
            } else if memory.relearning {
                2
            } else if memory.step < 2 {
                1
            } else if memory.interval_secs < 21 * 86400 {
                3
            } else {
                4
            };
            s.counts[kind] += 1;
            if let Some(created) = memory
                .created_at
                .or(row.get::<_, Option<i64>>(6)?)
                .and_then(|t| DateTime::from_timestamp(t, 0))
            {
                let date = study_day(created);
                if date >= cutoff {
                    s.added.entry(date.to_string()).or_default()[0] += 1;
                }
            } else {
                s.missing_creation += 1;
            }
            if !reviewed {
                continue;
            }
            s.reviewed_cards += 1;
            let elapsed = memory
                .last_review
                .map_or(0.0, |at| (now.timestamp() - at).max(0) as f32 / 86400.0);
            let r = fsrs.current_retrievability(
                fsrs::MemoryState {
                    stability: memory.stability,
                    difficulty: memory.difficulty,
                    stability_fast: memory.stability_fast,
                },
                elapsed,
            );
            if r.is_finite() {
                s.retrievability_total += r as f64;
                s.knowledge += r as f64;
                distribution(&mut s.retrievability, (r * 100.0).min(99.0), 10);
            }
            distribution(&mut s.intervals, memory.review_interval_days() as f32, 10);
            distribution(&mut s.stability, memory.stability, 10);
            distribution(
                &mut s.difficulty,
                ((memory.difficulty - 1.0) / 9.0 * 100.0).min(99.0),
                10,
            );
            if paused {
                continue;
            }
            s.daily_load += 1.0 / memory.review_interval_days().max(1) as f64;
            if due < day_start(now) {
                s.overdue += 1;
            }
            if due >= day_start(now) && due < day_start(now) + 90 * 86400 {
                let date = study_day(DateTime::from_timestamp(due, 0).unwrap());
                s.future.entry(date.to_string()).or_default()[0] += 1;
            }
        }
        // Include quiet days: otherwise sparse bars misrepresent the time axis.
        let first = if days == 0 {
            events.first().map(|e| e.date())
        } else {
            Some(cutoff)
        };
        if let Some(mut date) = first {
            while date <= today {
                let label = date.to_string();
                s.reviews.entry(label.clone()).or_default();
                s.times.entry(label.clone()).or_default();
                s.introduced.entry(label).or_default();
                date += chrono::Duration::days(1);
            }
        }
        for day in 0..90 {
            s.future
                .entry((today + chrono::Duration::days(day)).to_string())
                .or_default();
        }
        Ok(s)
    }
}

const COLORS: [Color32; 4] = [
    Color32::from_rgb(76, 163, 234),
    Color32::from_rgb(89, 192, 113),
    Color32::from_rgb(30, 133, 75),
    Color32::from_rgb(236, 139, 65),
];
fn chart(ui: &mut Ui, id: &str, data: &BTreeMap<String, [u64; 4]>, millis: bool) {
    if data.is_empty() {
        ui.weak("No data");
        return;
    }
    let max = data
        .values()
        .map(|v| v.iter().sum::<u64>())
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 145.), egui::Sense::hover());
    let count = data.len();
    let bar = (width / count as f32).max(0.1);
    for (i, (label, values)) in data.iter().enumerate() {
        let mut bottom = rect.bottom() - 24.;
        for (j, value) in values.iter().enumerate() {
            let height = *value as f32 / max * (rect.height() - 32.);
            ui.painter().rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(rect.left() + i as f32 * bar, bottom - height),
                    egui::pos2(
                        rect.left() + (i + 1) as f32 * bar - (bar * 0.12).min(2.),
                        bottom,
                    ),
                ),
                0.,
                COLORS[j],
            );
            bottom -= height;
        }
        let cell = egui::Rect::from_min_max(
            egui::pos2(rect.left() + i as f32 * bar, rect.top()),
            egui::pos2(rect.left() + (i + 1) as f32 * bar, rect.bottom()),
        );
        if response.hover_pos().is_some_and(|p| cell.contains(p)) {
            let total: u64 = values.iter().sum();
            let value = if millis {
                format!("{:.1} min", total as f64 / 60000.0)
            } else {
                total.to_string()
            };
            ui.interact(cell, ui.scope_id().with((id, i)), egui::Sense::hover())
                .on_hover_text(format!("{label}: {value}"));
        }
    }
    let total = data.values().flatten().sum::<u64>().max(1) as f32;
    let mut cumulative = 0.0;
    let points: Vec<_> = data
        .values()
        .enumerate()
        .map(|(i, v)| {
            cumulative += v.iter().sum::<u64>() as f32;
            egui::pos2(
                rect.left() + (i as f32 + 0.5) * bar,
                rect.bottom() - 24. - cumulative / total * (rect.height() - 32.),
            )
        })
        .collect();
    if points.len() > 1 {
        ui.painter().add(egui::Shape::line(
            points,
            egui::Stroke::new(1., ui.visuals().weak_text_color()),
        ));
    }
    let first = data.keys().next().unwrap();
    let last = data.keys().next_back().unwrap();
    let ink = ui.visuals().text_color();
    ui.painter().text(
        rect.left_bottom(),
        egui::Align2::LEFT_BOTTOM,
        first,
        egui::FontId::proportional(12.),
        ink,
    );
    ui.painter().text(
        rect.right_bottom(),
        egui::Align2::RIGHT_BOTTOM,
        last,
        egui::FontId::proportional(12.),
        ink,
    );
    let total: u64 = data.values().flatten().sum();
    ui.weak(if millis {
        format!("Total {:.1} minutes", total as f64 / 60000.0)
    } else {
        format!("Total {total}")
    });
}

#[derive(Default)]
pub(crate) struct View {
    scope: Scope,
    days: u32,
    cache: Option<Snapshot>,
    cache_key: Option<(u64, i64, Scope, u32)>,
}
impl View {
    pub fn show(&mut self, ui: &mut Ui, lib: &Library) -> Result<()> {
        if self.cache_key.is_none() && self.days == 0 {
            self.days = 365;
        }
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.scope, Scope::All, "All word cards");
            ui.selectable_value(&mut self.scope, Scope::Forward, "RU -> EN");
            ui.selectable_value(&mut self.scope, Scope::Reverse, "EN -> RU");
            ui.selectable_value(&mut self.scope, Scope::Grammar, "Grammar cards");
        });
        ui.horizontal_wrapped(|ui| {
            for (days, label) in [
                (30, "Month"),
                (90, "3 months"),
                (365, "Year"),
                (0, "All history"),
            ] {
                ui.selectable_value(&mut self.days, days, label);
            }
        });
        let now = Utc::now();
        let key = (
            lib.db.total_changes(),
            now.timestamp() / 60,
            self.scope,
            self.days,
        );
        if self.cache_key != Some(key) {
            self.cache = Some(Snapshot::load(&lib.db, self.scope, self.days, now)?);
            self.cache_key = Some(key);
        }
        let s = self.cache.as_ref().unwrap();
        ui.heading("Today");
        crate::design::stats_table(
            ui,
            "anki-today",
            &[
                ("Answers", s.today.answers.to_string()),
                ("Unique cards", s.today.unique.len().to_string()),
                (
                    "Again",
                    format!(
                        "{} · {} correct",
                        s.today.again,
                        percent(s.today.answers - s.today.again, s.today.answers)
                    ),
                ),
                (
                    "Learning / Review / Relearning",
                    format!(
                        "{} / {} / {}",
                        s.today.kinds[0],
                        s.today.kinds[1] + s.today.kinds[2],
                        s.today.kinds[3]
                    ),
                ),
                ("Filtered", "0".into()),
                (
                    "Mature correct",
                    percent(s.today.mature[1], s.today.mature.iter().sum()),
                ),
                (
                    "Recorded study time",
                    format!(
                        "{:.1} min · {} timed answers",
                        s.today.millis as f64 / 60000.,
                        s.today.timed
                    ),
                ),
                (
                    "Seconds per timed answer",
                    if s.today.timed == 0 {
                        "—".into()
                    } else {
                        format!(
                            "{:.1}",
                            s.today.millis as f64 / s.today.timed as f64 / 1000.
                        )
                    },
                ),
            ],
        );
        ui.weak("A review is one answer, including Again. The study day starts at 04:00. RU -> EN and EN -> RU are separate cards.");
        ui.add_space(12.);
        ui.heading("Future Due");
        chart(ui, "future", &s.future, false);
        ui.weak(format!(
            "Overdue: {} · Daily load: {:.2} reviews/day",
            s.overdue, s.daily_load
        ));
        ui.add_space(12.);
        ui.heading("Calendar");
        calendar(ui, &s.reviews, study_day(now));
        ui.add_space(12.);
        ui.heading("Reviews");
        ui.horizontal_wrapped(|ui| {
            for (i, name) in ["Learning", "Young", "Mature", "Relearning"]
                .iter()
                .enumerate()
            {
                ui.colored_label(COLORS[i], *name);
            }
        });
        chart(ui, "reviews", &s.reviews, false);
        ui.weak(format!(
            "Studied on {} days · {} answers · {} unique cards",
            s.reviews
                .values()
                .filter(|v| v.iter().sum::<u64>() > 0)
                .count(),
            s.total.answers,
            s.total.unique.len()
        ));
        ui.heading("Review Time");
        chart(ui, "times", &s.times, true);
        if s.total.timed < s.total.answers {
            ui.weak(format!(
                "{} historical answers have no recorded duration.",
                s.total.answers - s.total.timed
            ));
        }
        ui.add_space(12.);
        ui.heading("Card Counts");
        crate::design::stats_table(
            ui,
            "anki-counts",
            &[
                ("New", s.counts[0].to_string()),
                ("Learning", s.counts[1].to_string()),
                ("Relearning", s.counts[2].to_string()),
                ("Young (<21 days)", s.counts[3].to_string()),
                ("Mature (≥21 days)", s.counts[4].to_string()),
                ("Suspended", s.counts[5].to_string()),
            ],
        );
        for (name, data, unit) in [
            ("Review Intervals", &s.intervals, "days"),
            ("Card Stability", &s.stability, "days"),
            ("Card Difficulty", &s.difficulty, "%"),
            ("Card Retrievability", &s.retrievability, "%"),
        ] {
            ui.add_space(12.);
            ui.heading(name);
            ui.weak(unit);
            chart(ui, name, data, false);
        }
        ui.weak(format!(
            "Estimated total knowledge: {:.1} cards · Average retrievability: {}",
            s.knowledge,
            if s.reviewed_cards == 0 {
                "—".into()
            } else {
                format!(
                    "{:.1}%",
                    100. * s.retrievability_total / s.reviewed_cards as f64
                )
            }
        ));
        ui.add_space(12.);
        ui.heading("Hourly Breakdown");
        let hours: BTreeMap<_, _> = s
            .hours
            .iter()
            .enumerate()
            .map(|(h, v)| (format!("{h:02}:00"), [v[0], v[1], 0, 0]))
            .collect();
        chart(ui, "hours", &hours, false);
        egui::CollapsingHeader::new("Hourly success rates").show(ui, |ui| {
            for (h, v) in s.hours.iter().enumerate().filter(|(_, v)| v[0] + v[1] > 0) {
                ui.label(format!(
                    "{h:02}:00 · {} answers · {} correct",
                    v[0] + v[1],
                    percent(v[1], v[0] + v[1])
                ));
            }
        });
        ui.add_space(12.);
        ui.heading("Answer Buttons");
        egui::ScrollArea::horizontal()
            .id_salt("button-table-scroll")
            .show(ui, |ui| {
                egui::Grid::new("anki-buttons")
                    .striped(true)
                    .show(ui, |ui| {
                        for name in ["", "Again", "Hard", "Good", "Easy", "Correct"] {
                            ui.strong(name);
                        }
                        ui.end_row();
                        for (name, values) in ["Learning / Relearning", "Young", "Mature"]
                            .iter()
                            .zip(s.buttons)
                        {
                            ui.label(*name);
                            for v in values {
                                ui.label(v.to_string());
                            }
                            let total: u64 = values.iter().sum();
                            ui.label(percent(total - values[0], total));
                            ui.end_row();
                        }
                    });
            });
        ui.add_space(12.);
        ui.heading("True Retention");
        ui.weak("Again = fail; Hard / Good / Easy = pass. Only reviews or previous intervals of at least one day qualify, as in Anki 26.09.5.");
        egui::ScrollArea::horizontal()
            .id_salt("retention-table-scroll")
            .show(ui, |ui| {
                egui::Grid::new("anki-retention")
                    .striped(true)
                    .show(ui, |ui| {
                        for name in [
                            "Period",
                            "Young pass / fail",
                            "Young",
                            "Mature pass / fail",
                            "Mature",
                            "Total",
                        ] {
                            ui.strong(name);
                        }
                        ui.end_row();
                        for (name, r) in &s.retention {
                            ui.label(*name);
                            ui.label(format!("{} / {}", r.young[1], r.young[0]));
                            ui.label(percent(r.young[1], r.young.iter().sum()));
                            ui.label(format!("{} / {}", r.mature[1], r.mature[0]));
                            ui.label(percent(r.mature[1], r.mature.iter().sum()));
                            ui.label(percent(
                                r.young[1] + r.mature[1],
                                r.young.iter().sum::<u64>() + r.mature.iter().sum::<u64>(),
                            ));
                            ui.end_row();
                        }
                    });
            });
        ui.add_space(12.);
        ui.heading("Added");
        chart(ui, "added", &s.added, false);
        if s.missing_creation > 0 {
            ui.weak(format!(
                "Creation dates were not recorded for {} older cards.",
                s.missing_creation
            ));
        }
        ui.heading("Introduced");
        chart(ui, "introduced", &s.introduced, false);
        if s.inferred > 0 {
            ui.weak(format!("Review types for {} legacy answers are inferred from their history; their original timestamps and ratings are preserved.",s.inferred));
        }
        Ok(())
    }
}
fn calendar(ui: &mut Ui, data: &BTreeMap<String, [u64; 4]>, today: chrono::NaiveDate) {
    let max = data
        .values()
        .map(|v| v.iter().sum::<u64>())
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let weeks = ((ui.available_width() / 13.).floor() as i64).clamp(10, 53);
    let start = today - chrono::Duration::days(weeks * 7 - 1);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(weeks as f32 * 13., 7. * 13.),
        egui::Sense::hover(),
    );
    for n in 0..weeks * 7 {
        let date = start + chrono::Duration::days(n);
        let total: u64 = data.get(&date.to_string()).map_or(0, |v| v.iter().sum());
        let cell = egui::Rect::from_min_size(
            rect.min + egui::vec2((n / 7) as f32 * 13., (n % 7) as f32 * 13.),
            egui::vec2(11., 11.),
        );
        let fill = if total == 0 {
            ui.visuals().faint_bg_color
        } else {
            Color32::from_rgb(30, (80. + 175. * total as f32 / max) as u8, 80)
        };
        ui.painter().rect_filled(cell, 2., fill);
        ui.interact(
            cell,
            ui.scope_id().with(("calendar", n)),
            egui::Sense::hover(),
        )
        .on_hover_text(format!("{date}: {total} answers"));
    }
}

pub(crate) fn card_info(ui: &mut Ui, lib: &Library, e: &crate::library::Entry) -> Result<()> {
    let scope = if e.reverse {
        Scope::Reverse
    } else {
        Scope::Forward
    };
    let events = review_events_filtered(&lib.db, scope, Some(&e.id))?;
    let text: Option<String> = if e.reverse {
        lib.db
            .query_row(
                "SELECT schedule FROM reverse_study WHERE card=?",
                [&e.id],
                |r| r.get(0),
            )
            .ok()
            .flatten()
    } else {
        lib.db
            .query_row("SELECT schedule FROM cards WHERE id=?", [&e.id], |r| {
                r.get(0)
            })
            .ok()
    };
    let memory = text
        .and_then(|s| serde_json::from_str::<Memory>(&s).ok())
        .unwrap_or_default();
    let lapses = events
        .iter()
        .filter(|x| x.kind == ReviewKind::Review && x.rating == Rating::Again)
        .count();
    let state = if e.priority < 0 {
        "Suspended"
    } else if e.reviews == 0 {
        "New"
    } else if memory.relearning {
        "Relearning"
    } else if memory.step < 2 {
        "Learning"
    } else if memory.interval_secs < 21 * 86400 {
        "Young"
    } else {
        "Mature"
    };
    let f = scheduler(&load_weights(&lib.db));
    let r = memory.last_review.map(|at| {
        f.current_retrievability(
            fsrs::MemoryState {
                stability: memory.stability,
                difficulty: memory.difficulty,
                stability_fast: memory.stability_fast,
            },
            (Utc::now().timestamp() - at).max(0) as f32 / 86400.,
        )
    });
    crate::design::stats_table(
        ui,
        "anki-card-memory",
        &[
            ("State", state.into()),
            ("Lapses", lapses.to_string()),
            (
                "Interval",
                if e.reviews == 0 {
                    "—".into()
                } else {
                    format!("{} days", memory.review_interval_days())
                },
            ),
            (
                "Stability",
                if e.reviews == 0 {
                    "—".into()
                } else {
                    format!("{:.2} days", memory.stability)
                },
            ),
            (
                "Difficulty",
                if e.reviews == 0 {
                    "—".into()
                } else {
                    format!("{:.1}%", (memory.difficulty - 1.) / 9. * 100.)
                },
            ),
            (
                "Retrievability",
                r.map_or_else(|| "—".into(), |r| format!("{:.1}%", r * 100.)),
            ),
        ],
    );
    egui::CollapsingHeader::new("Review history").show(ui, |ui| {
        egui::ScrollArea::horizontal()
            .id_salt(("card-log", &e.id))
            .show(ui, |ui| {
                egui::Grid::new(("card-reviews", &e.id))
                    .striped(true)
                    .show(ui, |ui| {
                        for h in ["Date", "Type", "Rating", "Interval", "Time"] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for event in events.iter().rev().take(100) {
                            let date = DateTime::from_timestamp(event.at, 0)
                                .unwrap()
                                .with_timezone(&Local);
                            ui.label(date.format("%d.%m.%Y %H:%M:%S").to_string());
                            ui.label(format!(
                                "{:?}{}",
                                event.kind,
                                if event.inferred { "*" } else { "" }
                            ));
                            ui.label(format!("{:?}", event.rating));
                            ui.label(crate::design::interval_text(event.interval));
                            ui.label(event.duration_ms.map_or_else(
                                || "—".into(),
                                |ms| format!("{:.1}s", ms as f64 / 1000.),
                            ));
                            ui.end_row();
                        }
                    });
            });
        ui.weak("* Historical review type inferred from its recorded history.");
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    fn db() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        Ok(db)
    }
    #[allow(clippy::too_many_arguments)]
    fn event(
        db: &Connection,
        id: &str,
        card: &str,
        at: i64,
        rating: &str,
        kind: &str,
        prior: i64,
        duration: Option<u64>,
    ) -> Result<()> {
        db.execute(
            "INSERT OR IGNORE INTO cards VALUES(?1,?1,'test',NULL,0,'en','ru','',?2,0,1)",
            params![card, serde_json::to_string(&Memory::default())?],
        )?;
        let log = serde_json::json!({"scheduler_version":2,"review_kind":kind,"previous_interval_secs":prior,"interval_secs":600,"duration_ms":duration});
        db.execute(
            "INSERT INTO reviews VALUES(?,?,?,?,?,?)",
            params![id, card, rating, at, at + 600, log.to_string()],
        )?;
        Ok(())
    }
    #[test]
    fn every_answer_counts_but_learning_does_not_inflate_retention() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        let at = now.timestamp() - 10;
        event(&db, "1", "word", at, "Again", "learning", 60, Some(4000))?;
        event(
            &db,
            "2",
            "word",
            at + 1,
            "Again",
            "learning",
            60,
            Some(5000),
        )?;
        event(&db, "3", "word", at + 2, "Good", "learning", 60, None)?;
        let s = Snapshot::load(&db, Scope::All, 30, now)?;
        assert_eq!(
            (s.total.answers, s.total.again, s.total.unique.len()),
            (3, 2, 1)
        );
        assert_eq!((s.total.millis, s.total.timed), (9000, 2));
        assert_eq!(s.buttons[0], [2, 0, 1, 0]);
        assert_eq!(s.retention[5].1.young, [0, 0]);
        Ok(())
    }
    #[test]
    fn retention_uses_previous_interval_and_keeps_relearning_separate() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        let at = now.timestamp() - 10;
        event(
            &db,
            "1",
            "mature",
            at,
            "Again",
            "review",
            21 * 86400,
            Some(6000),
        )?;
        event(
            &db,
            "2",
            "mature",
            at + 1,
            "Good",
            "relearning",
            600,
            Some(3000),
        )?;
        event(
            &db,
            "3",
            "young",
            at + 2,
            "Hard",
            "review",
            5 * 86400,
            Some(4000),
        )?;
        let s = Snapshot::load(&db, Scope::All, 30, now)?;
        assert_eq!(s.total.kinds, [0, 1, 1, 1]);
        assert_eq!(s.retention[5].1.mature, [1, 0]);
        assert_eq!(s.retention[5].1.young, [0, 1]);
        assert_eq!(s.buttons[2], [1, 0, 0, 0]);
        assert_eq!(s.buttons[1], [0, 1, 0, 0]);
        assert_eq!(s.buttons[0], [0, 0, 1, 0]);
        Ok(())
    }
    #[test]
    fn old_hint_effects_and_missing_durations_are_explicit() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        db.execute(
            "INSERT INTO cards VALUES('word','word','test',NULL,0,'en','ru','','{}',0,1)",
            [],
        )?;
        db.execute(
            "INSERT INTO reviews VALUES('legacy','word','Good',?1,?1+600,'{\"hint_used\":true}')",
            [now.timestamp() - 1],
        )?;
        let raw: String = db.query_row("SELECT rating FROM reviews", [], |r| r.get(0))?;
        let s = Snapshot::load(&db, Scope::All, 30, now)?;
        assert_eq!(raw, "Good"); // never mutate immutable historical sync events
        assert_eq!(s.buttons[0], [0, 1, 0, 0]);
        assert_eq!((s.total.timed, s.inferred), (0, 1));
        Ok(())
    }
    #[test]
    fn directions_are_independent_cards_and_scopes_do_not_mix() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        let at = now.timestamp() - 2;
        event(&db, "1", "same", at, "Good", "review", 86400, None)?;
        db.execute("INSERT INTO reverse_study(card) VALUES('same')", [])?;
        db.execute(
            "INSERT INTO reverse_reviews VALUES('2','same','Again',?1,?1+600,'{}')",
            [at],
        )?;
        assert_eq!(
            Snapshot::load(&db, Scope::All, 30, now)?.total.unique.len(),
            2
        );
        let forward = Snapshot::load(&db, Scope::Forward, 30, now)?;
        let reverse = Snapshot::load(&db, Scope::Reverse, 30, now)?;
        assert_eq!((forward.total.answers, forward.total.again), (1, 0));
        assert_eq!((reverse.total.answers, reverse.total.again), (1, 1));
        Ok(())
    }
    #[test]
    fn relearning_preserves_review_interval_for_daily_load() -> Result<()> {
        let db = db()?;
        let memory = Memory {
            last_review: Some(Utc::now().timestamp()),
            stability: 14.,
            difficulty: 5.,
            stability_fast: 14.,
            relearning: true,
            interval_secs: 600,
            review_days: 14,
            ..Default::default()
        };
        db.execute(
            "INSERT INTO cards VALUES('rel','rel','test',NULL,0,'en','ru','',?1,?2,1)",
            params![
                serde_json::to_string(&memory)?,
                Utc::now().timestamp() + 600
            ],
        )?;
        let s = Snapshot::load(&db, Scope::Forward, 30, Utc::now())?;
        assert_eq!(s.counts[2], 1);
        assert!((s.daily_load - 1. / 14.).abs() < 1e-9);
        assert_eq!(s.intervals.get("00010–00019"), Some(&[1, 0, 0, 0]));
        Ok(())
    }

    #[test]
    fn statistics_layout_fits_phone_width_and_renders_all_sections() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-anki-stats-ui-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let ctx = egui::Context::default();
        crate::study::fonts(&ctx);
        let mut view = View::default();
        let mut width = 0.0;
        let mut error = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 820.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if let Err(e) = view.show(ui, &lib) {
                            error = Some(e);
                        }
                        width = ui.min_rect().width();
                    });
                });
            },
        );
        output.textures_delta.clear();
        if let Some(e) = error {
            return Err(e);
        }
        assert!(!output.shapes.is_empty());
        assert!(
            width <= 384.1,
            "statistics overflow phone viewport: {width}"
        );
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn old_activity_does_not_change_today_and_rollover_is_four_am() -> Result<()> {
        use chrono::TimeZone;
        let db = db()?;
        let local = Local
            .with_ymd_and_hms(2026, 12, 8, 3, 59, 0)
            .earliest()
            .unwrap();
        let now = local.with_timezone(&Utc);
        assert_eq!(study_day(now).to_string(), "2026-12-07");
        let after = (local + chrono::Duration::minutes(2)).with_timezone(&Utc);
        assert_eq!(study_day(after).to_string(), "2026-12-08");
        event(
            &db,
            "1",
            "old",
            now.timestamp() - 40 * 86400,
            "Good",
            "review",
            86400,
            None,
        )?;
        event(
            &db,
            "2",
            "new",
            now.timestamp() - 60,
            "Again",
            "review",
            86400,
            None,
        )?;
        let month = Snapshot::load(&db, Scope::All, 30, now)?;
        let all = Snapshot::load(&db, Scope::All, 0, now)?;
        assert_eq!((month.today.answers, all.today.answers), (1, 1));
        assert_eq!((month.total.answers, all.total.answers), (1, 2));
        assert_eq!(Snapshot::load(&db, Scope::All, 30, after)?.today.answers, 0);
        Ok(())
    }
}
