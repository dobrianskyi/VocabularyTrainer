//! Word-level goals are distinct from Anki card statistics. Each spelling in
//! the frequency list counts once, regardless of senses or study directions.
use crate::{
    design,
    library::{Library, Memory, Rating, load_weights, rating_label, scheduler, study_day},
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use eframe::egui::{self, Ui};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) const FREQUENCY: &str = include_str!("../assets/english-frequency.txt");
/// Only automatically unambiguous word forms are folded; independent
/// headwords such as the noun/verb "saw" remain separate.
pub(crate) fn frequency_head(word: &str) -> &str {
    static ALIASES: std::sync::OnceLock<HashMap<&'static str, &'static str>> = std::sync::OnceLock::new();
    ALIASES.get_or_init(|| include_str!("../assets/frequency-verb-aliases.tsv")
        .lines().filter_map(|line| line.split_once('\t')).collect())
        .get(word).copied().unwrap_or(word)
}
pub(crate) fn frequency_position(word: &str) -> Option<usize> {
    static RANKS: std::sync::OnceLock<HashMap<&'static str, usize>> = std::sync::OnceLock::new();
    RANKS.get_or_init(|| FREQUENCY.lines().enumerate().map(|(i, word)| (word, i + 1)).collect())
        .get(frequency_head(word)).copied()
}
fn key(word: &str) -> String {
    word.trim().to_lowercase().replace('’', "'")
}
/// Function words explained in frequency-glosses.tsv (is, does, anymore…):
/// basic vocabulary even when the list counts them under another headword.
pub(crate) fn is_function_word(word: &str) -> bool {
    static ITEMS: std::sync::OnceLock<HashSet<&'static str>> = std::sync::OnceLock::new();
    ITEMS
        .get_or_init(|| {
            include_str!("../assets/frequency-glosses.tsv")
                .lines()
                .filter_map(|line| {
                    let mut f = line.split('\t');
                    let word = f.next()?;
                    (!matches!(f.next(), Some("artifact" | "proper noun"))).then_some(word)
                })
                .collect()
        })
        .contains(word)
}
pub(crate) fn is_artifact(word: &str) -> bool {
    static ITEMS: std::sync::OnceLock<HashSet<&'static str>> = std::sync::OnceLock::new();
    ITEMS
        .get_or_init(|| {
            include_str!("../assets/frequency-glosses.tsv")
                .lines()
                .filter_map(|line| {
                    let mut f = line.split('\t');
                    let word = f.next()?;
                    (f.next() == Some("artifact")).then_some(word)
                })
                .collect()
        })
        .contains(word)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Unchecked,
    SelfReported,
    Learning,
    Remembered,
    Excluded,
}
#[derive(Clone, Debug)]
pub(crate) struct Word {
    pub word: String,
    pub rank: Option<usize>,
    pub status: Status,
    /// No probability is assigned to a self-reported claim.
    pub expected: f64,
    pub needs_meaning: bool,
    pub learn_direction: bool,
}
#[derive(Clone, Default, Debug)]
pub(crate) struct Band {
    pub total: usize,
    pub unchecked: usize,
    pub excluded: usize,
    pub self_reported: usize,
    pub learning: usize,
    pub remembered: usize,
    pub expected: f64,
    pub needs_meaning: usize,
}
impl Band {
    pub fn covered(&self) -> usize {
        self.total - self.unchecked
    }
    fn add(&mut self, w: &Word) {
        self.total += 1;
        match w.status {
            Status::Unchecked => self.unchecked += 1,
            Status::SelfReported => self.self_reported += 1,
            Status::Learning => self.learning += 1,
            Status::Remembered => self.remembered += 1,
            Status::Excluded => self.excluded += 1,
        }
        self.expected += w.expected;
        self.needs_meaning += usize::from(w.needs_meaning);
    }
}
#[derive(Default)]
struct Evidence {
    days: HashSet<chrono::NaiveDate>,
    last_pass: bool,
}
#[derive(Default)]
struct Source {
    known: bool,
    learn: [bool; 2],
    saved: bool,
    probabilities: Vec<f64>,
    reviewed: [bool; 2],
}
pub(crate) struct Profile {
    pub bands: [Band; 11],
    pub outside: Band,
    pub total: Band,
    pub words: Vec<Word>,
}
impl Profile {
    pub fn load(db: &Connection, now: DateTime<Utc>) -> Result<Self> {
        let mut sources = HashMap::<String, Source>::new();
        let mut answers = db.prepare("SELECT word,reverse,learn FROM discovery_answers")?;
        for row in answers.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u8>(1)? as usize,
                r.get::<_, bool>(2)?,
            ))
        })? {
            let (word, direction, learn) = row?;
            let source = sources.entry(key(&word)).or_default();
            if learn {
                source.learn[direction] = true;
            } else {
                source.known = true;
            }
        }
        let mut evidence = HashMap::<(String, bool), Evidence>::new();
        let mut stmt=db.prepare("SELECT card,reverse,rating,reviewed,log FROM word_history
            ORDER BY card,reverse,reviewed,coalesce(json_extract(log,'$.reviewed_ms'),reviewed*1000),seq,id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let at: i64 = row.get(3)?;
            if at > now.timestamp() {
                continue;
            }
            let id: String = row.get(0)?;
            let reverse: bool = row.get(1)?;
            let rating = rating_label(&row.get::<_, String>(2)?)?;
            let details: serde_json::Value = serde_json::from_str(&row.get::<_, String>(4)?)?;
            let evidence = evidence.entry((id, reverse)).or_default();
            if rating == Rating::Again {
                evidence.days.clear();
                evidence.last_pass = false;
            } else if details["hint_used"] != true {
                evidence
                    .days
                    .insert(study_day(DateTime::from_timestamp(at, 0).unwrap()));
                evidence.last_pass = true;
            } else {
                evidence.last_pass = false;
            }
        }
        let fsrs = scheduler(&load_weights(db));
        let mut stmt = db.prepare(
            "SELECT c.id,c.word,c.schedule,c.reviews,b.schedule,coalesce(b.reviews,0)
            FROM cards c LEFT JOIN reverse_study b ON b.card=c.id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let source = sources.entry(key(&row.get::<_, String>(1)?)).or_default();
            source.saved = true;
            let mut studied = false;
            for (reverse, column, reviews) in [
                (false, 2, row.get::<_, i64>(3)?),
                (true, 4, row.get::<_, i64>(5)?),
            ] {
                if reviews == 0 {
                    continue;
                }
                studied = true;
                source.reviewed[usize::from(reverse)] = true;
                let state = row
                    .get::<_, Option<String>>(column)?
                    .and_then(|s| serde_json::from_str::<Memory>(&s).ok());
                let independent = evidence
                    .get(&(id.clone(), reverse))
                    .is_some_and(|e| e.last_pass && e.days.len() >= 2);
                let probability = if let Some(m) =
                    state.filter(|m| !m.relearning && m.step >= 2 && independent)
                {
                    m.last_review
                        .filter(|at| *at <= now.timestamp())
                        .map_or(0., |at| {
                            fsrs.current_retrievability(
                                fsrs::MemoryState {
                                    stability: m.stability,
                                    difficulty: m.difficulty,
                                    stability_fast: m.stability_fast,
                                },
                                (now.timestamp() - at).max(0) as f32 / 86400.,
                            )
                        }) as f64
                } else {
                    0.
                };
                source.probabilities.push(if probability.is_finite() {
                    probability.clamp(0., 1.)
                } else {
                    0.
                });
            }
            // An unstudied additional meaning is not evidence of knowing the word.
            if !studied {
                source.probabilities.push(0.);
            }
        }
        // Preserve old card IDs and schedules, but count recognised inflected
        // spellings under their headword in the coverage report.
        let old_sources = std::mem::take(&mut sources);
        for (word, source) in old_sources {
            let target = sources.entry(frequency_head(&word).to_owned()).or_default();
            target.known |= source.known;
            target.saved |= source.saved;
            for i in 0..2 {
                target.learn[i] |= source.learn[i];
                target.reviewed[i] |= source.reviewed[i];
            }
            target.probabilities.extend(source.probabilities);
        }
        let ranks: HashMap<_, _> = FREQUENCY
            .lines()
            .enumerate()
            .map(|(i, w)| (w, i + 1))
            .collect();
        let mut words: Vec<_> = FREQUENCY.lines().map(|w| w.to_owned()).collect();
        let mut outside: Vec<_> = sources
            .keys()
            .filter(|w| !ranks.contains_key(w.as_str()))
            .cloned()
            .collect();
        outside.sort();
        words.extend(outside);
        let mut profile = Self {
            bands: Default::default(),
            outside: Band::default(),
            total: Band::default(),
            words: vec![],
        };
        for word in words {
            let rank = ranks.get(word.as_str()).copied();
            let source = sources.remove(&word).unwrap_or_default();
            let has_learning = source.saved || source.learn.iter().any(|v| *v);
            let missing_direction = (0..2).any(|i| source.learn[i] && !source.reviewed[i]);
            let artifact = is_artifact(&word);
            let expected = if artifact || source.probabilities.is_empty() || missing_direction {
                0.
            } else {
                source.probabilities.into_iter().fold(1., f64::min)
            };
            let status = if artifact {
                Status::Excluded
            } else if has_learning {
                if expected >= 0.9 - 1e-6 {
                    Status::Remembered
                } else {
                    Status::Learning
                }
            } else if source.known {
                Status::SelfReported
            } else {
                Status::Unchecked
            };
            let item = Word {
                word,
                rank,
                status,
                expected,
                needs_meaning: !artifact && !source.saved && source.learn.iter().any(|v| *v),
                learn_direction: !source.learn[0] && source.learn[1],
            };
            profile.total.add(&item);
            if let Some(rank) = rank {
                profile.bands[(rank - 1) / 1000].add(&item);
            } else {
                profile.outside.add(&item);
            }
            profile.words.push(item);
        }
        Ok(profile)
    }
}

#[derive(Default)]
pub(crate) struct View {
    cache: Option<Profile>,
    cache_key: Option<(u64, i64)>,
    meanings: BTreeMap<String, String>,
    pending_page: usize,
}
impl View {
    fn update(&mut self, lib: &Library) -> Result<()> {
        let now = Utc::now();
        let key = (lib.db.total_changes(), now.timestamp() / 60);
        if self.cache_key != Some(key) {
            self.cache = Some(Profile::load(&lib.db, now)?);
            self.cache_key = Some(key);
        }
        Ok(())
    }
    pub fn summary(&mut self, ui: &mut Ui, lib: &Library) -> Result<bool> {
        self.update(lib)?;
        let p = self.cache.as_ref().unwrap();
        ui.heading("Distinct spellings · vocabulary estimate");
        design::stats_table(
            ui,
            "word-knowledge-summary",
            &[
                (
                    "Marked known (self-report)",
                    p.total.self_reported.to_string(),
                ),
                ("Learning", p.total.learning.to_string()),
                ("Non-word fragments excluded", p.total.excluded.to_string()),
                (
                    "Likely remembered (review-based)",
                    p.total.remembered.to_string(),
                ),
                (
                    "Expected recall from confirmed words",
                    format!("{:.1} words", p.total.expected),
                ),
            ],
        );
        ui.weak("One spelling counts once, across meanings and directions. Self-reports are separate from review evidence.");
        Ok(ui.button("Coverage by thousands").clicked())
    }
    pub fn show(&mut self, ui: &mut Ui, lib: &Library) -> Result<bool> {
        self.update(lib)?;
        let p = self.cache.as_ref().unwrap();
        let mut changed = false;
        egui::ScrollArea::vertical().id_salt("word-coverage").show(ui,|ui|->Result<()> {
            ui.heading("Frequency-list positions");
            ui.weak(format!("All {} entries are included. Learning does not mean mastered.", FREQUENCY.lines().count()));
            ui.weak("Verb forms are grouped where the base form is unambiguous; other word forms remain separate.");
            for (i,band) in p.bands.iter().enumerate() {
                ui.add_space(12.);
                ui.heading(format!("{}–{}",i*1000+1,(i+1)*1000));
                ui.add(egui::ProgressBar::new(band.covered() as f32/band.total.max(1) as f32).text(format!("{} / {} positions assessed",band.covered(),band.total)));
                band_table(ui,&format!("coverage-{i}"),band);
            }
            if p.outside.total>0 {
                ui.add_space(12.);ui.heading("Outside the frequency list");
                band_table(ui,"coverage-outside",&p.outside);
            }
            ui.add_space(12.);
            ui.weak("Review-based confirmation requires correct independent answers on two different study days since the last failure, and completion of learning. Likely remembered requires at least 90% predicted recall now. For multiple studied meanings or directions, the weakest estimate is used; untested directions are not inferred.");
            ui.weak("Expected recall sums these probabilities once per word. Marked-known claims are not assigned an invented probability. Estimates decrease with time and after failures.");
            egui::CollapsingHeader::new("Self-reported decisions by direction").show(ui,|ui| crate::discovery::statistics(ui,lib)).body_returned.transpose()?;
            if p.total.needs_meaning>0 {
                ui.add_space(12.);ui.heading(format!("Awaiting a meaning · {}",p.total.needs_meaning));
                ui.weak("These items are marked for learning, but have no ready offline definition. Add a meaning to create a practice card; they are not counted as learned.");
                let pages=p.total.needs_meaning.div_ceil(30);
                self.pending_page=self.pending_page.min(pages.saturating_sub(1));
                ui.horizontal(|ui|{
                    if ui.add_enabled(self.pending_page>0,egui::Button::new("Previous page")).clicked(){self.pending_page-=1;}
                    ui.label(format!("{} / {pages}",self.pending_page+1));
                    if ui.add_enabled(self.pending_page+1<pages,egui::Button::new("Next page")).clicked(){self.pending_page+=1;}
                });
                for item in p.words.iter().filter(|w|w.needs_meaning).skip(self.pending_page*30).take(30) {
                    ui.label(&item.word);
                    let value=self.meanings.entry(item.word.clone()).or_default();
                    #[cfg(target_os="android")]
                    crate::mobile::edit_field(ui,&format!("Meaning for {}",item.word),value,false);
                    #[cfg(not(target_os="android"))]
                    ui.add(egui::TextEdit::singleline(value).hint_text("Russian meaning").desired_width(ui.available_width()));
                    if ui.add_enabled(!value.trim().is_empty(),egui::Button::new("Save meaning and start practice")).clicked() {
                        crate::discovery::record(lib,&crate::library::Entry{
                            word:item.word.clone(),meaning:value.trim().to_owned(),en:item.word.clone(),ru:value.trim().to_owned(),
                            rank:item.rank.map(|r|r as u32),..Default::default()
                        },item.learn_direction,true)?;
                        changed=true;
                    }
                }
            }
            Ok(())
        }).inner?;
        Ok(changed)
    }
}
fn band_table(ui: &mut Ui, id: &str, b: &Band) {
    design::stats_table(
        ui,
        id,
        &[
            ("Not checked", b.unchecked.to_string()),
            ("Non-word fragments excluded", b.excluded.to_string()),
            ("Marked known (self-report)", b.self_reported.to_string()),
            ("Learning / needs review", b.learning.to_string()),
            ("Likely remembered (review-based)", b.remembered.to_string()),
            (
                "Expected recall from confirmed words",
                format!("{:.1} words", b.expected),
            ),
            ("Awaiting a meaning", b.needs_meaning.to_string()),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    #[test]
    fn independent_meanings_survive_without_unfolding_regular_verbs() {
        assert_eq!(frequency_head("worked"), "work");
        for word in ["would", "could", "annoying", "arms", "data", "saw"] {
            assert_eq!(frequency_head(word), word);
            assert!(frequency_position(word).is_some(), "{word}");
        }
    }
    fn db() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        Ok(db)
    }
    fn card(
        db: &Connection,
        id: &str,
        word: &str,
        now: DateTime<Utc>,
        stability: f32,
    ) -> Result<()> {
        let state = Memory {
            stability,
            difficulty: 5.,
            stability_fast: stability,
            last_review: Some(now.timestamp()),
            step: 2,
            interval_secs: 10 * 86400,
            review_days: 10,
            ..Default::default()
        };
        db.execute(
            "INSERT INTO cards VALUES(?1,?2,?1,NULL,0,'en','ru','',?3,?4,2)",
            params![
                id,
                word,
                serde_json::to_string(&state)?,
                now.timestamp() + 86400
            ],
        )?;
        Ok(())
    }
    fn review(
        db: &Connection,
        id: &str,
        card: &str,
        at: i64,
        reverse: bool,
        rating: &str,
        hint: bool,
    ) -> Result<()> {
        let log = serde_json::json!({"hint_used":hint});
        let table = if reverse {
            "reverse_reviews"
        } else {
            "reviews"
        };
        db.execute(
            &format!("INSERT INTO {table} VALUES(?,?,?,?,?,?)"),
            params![id, card, rating, at, at + 86400, log.to_string()],
        )?;
        Ok(())
    }
    fn item<'a>(p: &'a Profile, w: &str) -> &'a Word {
        p.words.iter().find(|x| x.word == w).unwrap()
    }
    #[test]
    fn coverage_ui_fits_a_phone_and_exposes_all_pending_pages() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-word-coverage-ui-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for (i, w) in FREQUENCY.lines().take(40).enumerate() {
            lib.db.execute(
                "INSERT INTO discovery_answers VALUES(?1,0,1,?2,1)",
                rusqlite::params![w, (i + 1) as i64],
            )?;
        }
        let ctx = egui::Context::default();
        crate::study::fonts(&ctx);
        let mut view = View::default();
        let mut width = 0.;
        let mut error = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400., 820.),
                )),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    if let Err(e) = view.show(ui, &lib) {
                        error = Some(e);
                    }
                    width = ui.min_rect().width();
                });
            },
        );
        output.textures_delta.clear();
        if let Some(e) = error {
            return Err(e);
        }
        assert!(width <= 384.1, "coverage overflow: {width}");
        assert_eq!(view.cache.as_ref().unwrap().total.needs_meaning, 40);
        assert_eq!(view.meanings.len(), 30);
        view.pending_page = 1;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            view.show(ui, &lib).unwrap();
        });
        output.textures_delta.clear();
        assert_eq!(view.meanings.len(), 40);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn all_ten_thousands_are_counted_and_categories_partition_each_band() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        let p = Profile::load(&db, now)?;
        assert_eq!(p.words.len(), 10243);
        assert_eq!(
            p.words
                .iter()
                .map(|w| &w.word)
                .collect::<HashSet<_>>()
                .len(),
            10243
        );
        assert_eq!(
            p.bands.iter().map(|b| b.total).collect::<Vec<_>>(),
            [1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 243]
        );
        assert_eq!(p.total.unchecked + p.total.excluded, 10243);
        db.execute(
            "INSERT INTO discovery_answers VALUES('you',0,0,1,1),('you',1,0,1,1),('i',0,1,2,1)",
            [],
        )?;
        let p = Profile::load(&db, now)?;
        assert_eq!(
            (p.total.self_reported, p.total.learning, p.total.unchecked),
            (1, 1, 10241 - p.total.excluded)
        );
        assert_eq!(p.bands[0].covered(), 2 + p.bands[0].excluded);
        assert!(item(&p, "i").needs_meaning);
        for b in p.bands {
            assert_eq!(
                b.unchecked + b.self_reported + b.learning + b.remembered + b.excluded,
                b.total
            );
        }
        assert_eq!(p.total.expected, 0.); // no probability invented for a self-report
        Ok(())
    }
    #[test]
    fn saved_words_are_learning_and_known_claims_never_override_failed_reviews() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        card(&db, "you-card", "you", now, 50.)?;
        db.execute("INSERT INTO discovery_answers VALUES('you',0,0,1,1)", [])?;
        review(
            &db,
            "1",
            "you-card",
            now.timestamp() - 2 * 86400,
            false,
            "Good",
            false,
        )?;
        review(
            &db,
            "2",
            "you-card",
            now.timestamp() - 86400,
            false,
            "Good",
            false,
        )?;
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "you").status, Status::Remembered);
        review(&db, "3", "you-card", now.timestamp(), false, "Again", false)?;
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "you").status, Status::Learning);
        assert_eq!(item(&p, "you").expected, 0.);
        Ok(())
    }
    #[test]
    fn same_day_repetitions_and_hints_are_not_confirmation() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        card(&db, "card", "you", now, 50.)?;
        let start = crate::library::day_start(now);
        for n in 0..5 {
            review(&db, &n.to_string(), "card", start + n, false, "Good", false)?;
        }
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "you").status, Status::Learning);
        review(&db, "yesterday", "card", start - 86400, false, "Easy", true)?;
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "you").expected, 0.);
        Ok(())
    }
    #[test]
    fn meanings_and_directions_count_once_using_the_weakest_observed_state() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        card(&db, "card", "you", now, 50.)?;
        for (id, at) in [("1", now.timestamp() - 86400), ("2", now.timestamp())] {
            review(&db, id, "card", at, false, "Good", false)?;
        }
        let text: String = db.query_row("SELECT schedule FROM cards", [], |r| r.get(0))?;
        db.execute(
            "INSERT INTO reverse_study(card,schedule,reviews) VALUES('card',?1,2)",
            [text],
        )?;
        for (id, at) in [("r1", now.timestamp() - 86400), ("r2", now.timestamp())] {
            review(&db, id, "card", at, true, "Good", false)?;
        }
        let p = Profile::load(&db, now)?;
        assert_eq!(p.total.remembered, 1);
        assert!(p.total.expected <= 1.);
        review(&db, "r3", "card", now.timestamp() + 1, true, "Again", false)?;
        let p = Profile::load(&db, now + chrono::Duration::seconds(2))?;
        assert_eq!(item(&p, "you").expected, 0.);
        // A newly added, unstudied meaning also prevents overstating knowledge.
        card(&db, "other-sense", "you", now, 50.)?;
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "you").status, Status::Learning);
        Ok(())
    }
    #[test]
    fn memory_estimate_decays_and_outside_words_do_not_change_frequency_denominators() -> Result<()>
    {
        let db = db()?;
        let now = Utc::now();
        card(&db, "card", "you", now, 10.)?;
        for (id, at) in [("1", now.timestamp() - 86400), ("2", now.timestamp())] {
            review(&db, id, "card", at, false, "Good", false)?;
        }
        card(&db, "outside", "unlisted-example-word", now, 10.)?;
        let today = Profile::load(&db, now)?;
        let later = Profile::load(&db, now + chrono::Duration::days(365))?;
        assert!(item(&later, "you").expected < item(&today, "you").expected);
        assert_eq!(item(&later, "you").status, Status::Learning);
        assert_eq!(today.outside.total, 1);
        assert_eq!(today.bands.iter().map(|b| b.total).sum::<usize>(), 10243);
        Ok(())
    }
}
