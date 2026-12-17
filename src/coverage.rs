//! Word-level goals are distinct from Anki card statistics. Each spelling in
//! the frequency list counts once, regardless of senses or study directions.
use crate::{
    design,
    library::{Library, Memory, Rating, load_weights, rating_label, scheduler, study_day},
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use eframe::egui::{self, Ui};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The learner frequency list, one word per line, most frequent first.
pub(crate) fn frequency() -> &'static str {
    crate::dictionary::text("frequency")
}
/// Only automatically unambiguous word forms are folded; independent
/// headwords such as the noun/verb "saw" remain separate.
pub(crate) fn frequency_head(word: &str) -> &str {
    static ALIASES: std::sync::OnceLock<HashMap<&'static str, &'static str>> = std::sync::OnceLock::new();
    ALIASES.get_or_init(|| crate::dictionary::text("frequency_aliases")
        .lines().filter_map(|line| line.split_once('\t')).collect())
        .get(word).copied().unwrap_or(word)
}
pub(crate) fn frequency_position(word: &str) -> Option<usize> {
    static RANKS: std::sync::OnceLock<HashMap<&'static str, usize>> = std::sync::OnceLock::new();
    RANKS.get_or_init(|| frequency().lines().enumerate().map(|(i, word)| (word, i + 1)).collect())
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
            crate::dictionary::text("glosses")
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
fn gloss_kind(word: &str) -> Option<&'static str> {
    static ITEMS: std::sync::OnceLock<HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    ITEMS
        .get_or_init(|| {
            crate::dictionary::text("glosses")
                .lines()
                .filter_map(|line| {
                    let mut f = line.split('\t');
                    let word = f.next()?;
                    let pos = f.next()?;
                    matches!(pos, "artifact" | "proper noun").then_some((word, pos))
                })
                .collect()
        })
        .get(word)
        .copied()
}
pub(crate) fn is_artifact(word: &str) -> bool {
    gloss_kind(word) == Some("artifact")
}
/// Non-word fragments and names (proper nouns) are not vocabulary: Discover
/// skips them and they are left out of every frequency denominator.
pub(crate) fn is_excluded(word: &str) -> bool {
    gloss_kind(word).is_some()
}

/// Wilson score interval (95% for z = 1.96) for a share of `k` successes out
/// of `n`; `k` may be fractional (expected recall, calibrated self-reports).
pub(crate) fn wilson(k: f64, n: f64) -> (f64, f64) {
    if n <= 0. {
        return (0., 1.);
    }
    let z = 1.959_963_984_540_054_f64;
    let p = (k / n).clamp(0., 1.);
    let z2 = z * z;
    let centre = (p + z2 / (2. * n)) / (1. + z2 / n);
    let half = z / (1. + z2 / n) * (p * (1. - p) / n + z2 / (4. * n * n)).sqrt();
    ((centre - half).max(0.), (centre + half).min(1.))
}
/// Share of "I know it" answers that hold up in spot checks. The prior
/// (4 of 5) reflects that self-reports on frequent words are usually right;
/// a few checks per band quickly replace it with the user's own rate.
pub(crate) fn calibration(confirmed: usize, checked: usize) -> f64 {
    (confirmed as f64 + 4.) / (checked as f64 + 5.)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Unchecked,
    SelfReported,
    /// "Learn this word" was pressed or a card was saved, but no meaning or
    /// direction of it has been reviewed yet.
    Queued,
    Learning,
    Remembered,
    Excluded,
}
/// What the active practice direction says about a word for the estimate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sample {
    None,
    /// "Learn this word" or a failed spot check.
    Unknown,
    /// Reviewed in the active direction: current recall probability, which
    /// stays 0 until review evidence is confirmed.
    Reviewed(f64),
    /// "I know it", not spot-checked: counted with the band's calibration.
    Claimed,
    /// "I know it", then remembered in a spot check.
    Confirmed,
}
#[derive(Clone, Debug)]
pub(crate) struct Word {
    pub word: String,
    pub rank: Option<usize>,
    pub status: Status,
    /// Weakest recall probability among reviewed meanings and directions.
    /// No probability is assigned to a self-reported claim.
    pub expected: f64,
    pub needs_meaning: bool,
    pub learn_direction: bool,
    #[allow(dead_code)] // read by tests
    pub sample: Sample,
}
#[derive(Clone, Default, Debug)]
pub(crate) struct Band {
    pub total: usize,
    pub unchecked: usize,
    pub excluded: usize,
    pub self_reported: usize,
    pub queued: usize,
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
            Status::Queued => self.queued += 1,
            Status::Learning => self.learning += 1,
            Status::Remembered => self.remembered += 1,
            Status::Excluded => self.excluded += 1,
        }
        self.expected += w.expected;
        self.needs_meaning += usize::from(w.needs_meaning);
    }
}
/// Sample of one band of the word list (a level or a C2 part) in the active direction.
#[derive(Clone, Default, Debug)]
pub(crate) struct BandEstimate {
    /// Positions that are vocabulary (fragments and names excluded).
    pub size: usize,
    /// Words with evidence: a Discover answer or a reviewed card.
    pub n: usize,
    /// Known among them: calibrated self-reports plus recall probabilities.
    pub k: f64,
    pub claimed: usize,
    pub checked: usize,
    pub confirmed: usize,
    pub calibration: f64,
    /// Estimated known words in the band with its 95% interval.
    pub range: Option<(f64, f64, f64)>,
}
impl BandEstimate {
    fn add(&mut self, sample: Sample) {
        self.size += 1;
        match sample {
            Sample::None => return,
            Sample::Unknown => {}
            Sample::Reviewed(p) => self.k += p,
            Sample::Claimed => self.claimed += 1,
            Sample::Confirmed => self.k += 1.,
        }
        self.n += 1;
    }
    fn finish(&mut self) {
        self.calibration = calibration(self.confirmed, self.checked);
        self.k += self.claimed as f64 * self.calibration;
        if self.n > 0 {
            let (n, size) = (self.n as f64, self.size as f64);
            let (low, high) = wilson(self.k, n);
            self.range = Some((size * self.k / n, size * low, size * high));
        }
    }
}
/// Fewer checked words than this in a band are not extrapolated: a couple of
/// reviewed video words would otherwise stand for a whole band.
pub(crate) const MIN_BAND_SAMPLE: usize = 10;
#[derive(Clone, Default, Debug)]
pub(crate) struct Estimate {
    pub bands: Vec<BandEstimate>,
    pub known: f64,
    pub low: f64,
    pub high: f64,
    /// Checked words in the extrapolated bands.
    pub checked: usize,
    pub sampled: usize,
    /// Known words counted one by one in bands that are not sampled enough.
    pub direct: f64,
}
impl Estimate {
    /// Unsampled bands get no guess, only their individually known words.
    /// Band intervals are independent, so the distances to the bounds are
    /// combined in quadrature.
    fn new(mut bands: Vec<BandEstimate>) -> Self {
        let (mut known, mut below, mut above, mut direct) = (0., 0., 0., 0.);
        let (mut checked, mut sampled) = (0, 0);
        for band in &mut bands {
            band.finish();
            if band.n < MIN_BAND_SAMPLE {
                direct += band.k;
                band.range = None;
            }
            if let Some((mid, low, high)) = band.range {
                known += mid;
                below += (mid - low).powi(2);
                above += (high - mid).powi(2);
                checked += band.n;
                sampled += 1;
            }
        }
        Self {
            bands,
            known: known + direct,
            low: (known - below.sqrt()).max(0.) + direct,
            high: known + above.sqrt() + direct,
            checked,
            sampled,
            direct,
        }
    }
}
#[derive(Default)]
struct Evidence {
    days: HashSet<chrono::NaiveDate>,
    last_pass: bool,
}
#[derive(Default)]
struct Source {
    known: [bool; 2],
    learn: [bool; 2],
    /// Latest spot check of an "I know it" answer, per direction.
    check: [Option<bool>; 2],
    saved: bool,
    /// (direction, recall probability, remembered) per reviewed card side.
    pairs: Vec<(usize, f64, bool)>,
}
/// Review evidence keeps a word remembered between due dates: the predicted
/// recall alone dips below desired retention right before every review.
pub(crate) const REMEMBERED_STABILITY_DAYS: f32 = 21.;
pub(crate) fn remembered(confirmed: bool, stability: f32, recall: f64) -> bool {
    confirmed && (stability >= REMEMBERED_STABILITY_DAYS || recall >= 0.9 - 1e-6)
}
pub(crate) struct Profile {
    pub bands: [Band; crate::study::BAND_COUNT],
    pub outside: Band,
    pub total: Band,
    pub words: Vec<Word>,
    /// Active practice direction (presentation_settings.reverse).
    pub reverse: bool,
    pub estimate: Estimate,
}
impl Profile {
    pub fn load(db: &Connection, now: DateTime<Utc>) -> Result<Self> {
        let reverse = db
            .query_row("SELECT reverse FROM presentation_settings WHERE id=1", [], |r| r.get(0))
            .optional()?
            .unwrap_or(false);
        Self::load_for(db, now, reverse)
    }
    pub fn load_for(db: &Connection, now: DateTime<Utc>, reverse: bool) -> Result<Self> {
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
                source.known[direction] = true;
            }
        }
        let mut checks = db.prepare("SELECT word,reverse,remembered FROM known_checks")?;
        for row in checks.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u8>(1)? as usize,
                r.get::<_, bool>(2)?,
            ))
        })? {
            let (word, direction, remembered) = row?;
            sources.entry(key(&word)).or_default().check[direction] = Some(remembered);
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
            for (side, column, reviews) in [
                (false, 2, row.get::<_, i64>(3)?),
                (true, 4, row.get::<_, i64>(5)?),
            ] {
                // An unreviewed meaning or direction is no evidence either way.
                if reviews == 0 {
                    continue;
                }
                let state = row
                    .get::<_, Option<String>>(column)?
                    .and_then(|s| serde_json::from_str::<Memory>(&s).ok());
                let independent = evidence
                    .get(&(id.clone(), side))
                    .is_some_and(|e| e.last_pass && e.days.len() >= 2);
                let confirmed = state.filter(|m| !m.relearning && m.step >= 2 && independent);
                let probability = confirmed.map_or(0., |m| {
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
                });
                let probability = if probability.is_finite() {
                    probability.clamp(0., 1.)
                } else {
                    0.
                };
                source.pairs.push((
                    usize::from(side),
                    probability,
                    remembered(
                        confirmed.is_some(),
                        confirmed.map_or(0., |m| m.stability),
                        probability,
                    ),
                ));
            }
        }
        // Preserve old card IDs and schedules, but count recognised inflected
        // spellings under their headword in the coverage report.
        let old_sources = std::mem::take(&mut sources);
        for (word, source) in old_sources {
            let target = sources.entry(frequency_head(&word).to_owned()).or_default();
            target.saved |= source.saved;
            for i in 0..2 {
                target.known[i] |= source.known[i];
                target.learn[i] |= source.learn[i];
                target.check[i] = match (target.check[i], source.check[i]) {
                    (Some(a), Some(b)) => Some(a && b),
                    (a, b) => a.or(b),
                };
            }
            target.pairs.extend(source.pairs);
        }
        let ranks: HashMap<_, _> = frequency()
            .lines()
            .enumerate()
            .map(|(i, w)| (w, i + 1))
            .collect();
        let mut words: Vec<_> = frequency().lines().map(|w| w.to_owned()).collect();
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
            reverse,
            estimate: Estimate::default(),
        };
        let active = usize::from(reverse);
        let mut estimate = vec![BandEstimate::default(); crate::study::BAND_COUNT];
        for word in words {
            let rank = ranks.get(word.as_str()).copied();
            let source = sources.remove(&word).unwrap_or_default();
            let excluded = is_excluded(&word);
            let reviewed = !source.pairs.is_empty();
            let expected = if excluded || !reviewed {
                0.
            } else {
                source.pairs.iter().map(|p| p.1).fold(1., f64::min)
            };
            let status = if excluded {
                Status::Excluded
            } else if reviewed {
                if source.pairs.iter().all(|p| p.2) {
                    Status::Remembered
                } else {
                    Status::Learning
                }
            } else if source.saved || source.learn.iter().any(|v| *v) {
                Status::Queued
            } else if source.known[active] {
                Status::SelfReported
            } else {
                Status::Unchecked
            };
            let active_recall = source
                .pairs
                .iter()
                .filter(|p| p.0 == active)
                .map(|p| p.1)
                .reduce(f64::min);
            let sample = if let Some(p) = active_recall {
                Sample::Reviewed(p)
            } else if source.learn[active] || source.check[active] == Some(false) {
                Sample::Unknown
            } else if source.known[active] {
                if source.check[active] == Some(true) {
                    Sample::Confirmed
                } else {
                    Sample::Claimed
                }
            } else if source.learn[1 - active] {
                // Not knowing a word one way leaves it out of the other
                // direction's Discover sample; it is not known there either.
                Sample::Unknown
            } else {
                Sample::None
            };
            let needs_meaning =
                !is_artifact(&word) && !source.saved && source.learn.iter().any(|v| *v);
            let item = Word {
                word,
                rank,
                status,
                expected,
                needs_meaning,
                learn_direction: !source.learn[0] && source.learn[1],
                sample,
            };
            profile.total.add(&item);
            if let Some(rank) = rank {
                let band = crate::study::band_index(Some(rank as u32));
                profile.bands[band].add(&item);
                if !excluded {
                    let e = &mut estimate[band];
                    e.add(sample);
                    if let Some(remembered) = source.check[active] {
                        e.checked += 1;
                        e.confirmed += usize::from(remembered);
                    }
                }
            } else {
                profile.outside.add(&item);
            }
            profile.words.push(item);
        }
        profile.estimate = Estimate::new(estimate);
        Ok(profile)
    }
}

/// "A1 · 1–1,306": the band's level and its list positions.
pub(crate) fn band_label(band: usize) -> String {
    let range = crate::study::band_range(band);
    format!("{} · {}–{}", crate::study::BANDS[band].0, thousands((range.start + 1) as f64), thousands(range.end as f64))
}
pub(crate) fn thousands(value: f64) -> String {
    let digits = format!("{:.0}", value.max(0.).round());
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
fn direction_label(reverse: bool) -> &'static str {
    if reverse {
        "English to Russian (recognition)"
    } else {
        "Russian to English (recall)"
    }
}
/// The headline sentence of the vocabulary estimate.
pub(crate) fn headline(e: &Estimate) -> String {
    if e.sampled == 0 {
        return format!(
            "No band is sampled yet: answer at least {MIN_BAND_SAMPLE} words of a band in Discover words to get an estimate."
        );
    }
    format!(
        "≈ {} words known (95%: {}–{}), based on {} checked words in {} {}",
        thousands(e.known),
        thousands(e.low),
        thousands(e.high),
        thousands(e.checked as f64),
        e.sampled,
        if e.sampled == 1 { "band" } else { "bands" }
    )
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
        let e = &p.estimate;
        ui.heading("Vocabulary estimate");
        ui.label(egui::RichText::new(headline(e)).size(18.).strong());
        ui.weak(format!("Direction: {}.", direction_label(p.reverse)));
        if e.sampled > 0 {
            let sampled: Vec<_> = e
                .bands
                .iter()
                .enumerate()
                .filter(|(_, b)| b.range.is_some())
                .map(|(i, _)| band_label(i))
                .collect();
            let missing = e.bands.len() - e.sampled;
            if missing > 0 {
                ui.weak(format!(
                    "Sampled: {}. The other {missing} bands get no guess ({} known words there are counted one by one), so this is a lower bound.",
                    sampled.join(", "),
                    thousands(e.direct)
                ));
            } else {
                ui.weak(format!("Sampled: {}.", sampled.join(", ")));
            }
            let (checked, confirmed) = e
                .bands
                .iter()
                .fold((0, 0), |(a, b), x| (a + x.checked, b + x.confirmed));
            ui.weak(if checked == 0 {
                "Unchecked “I know it” answers count as 80% known until spot checks give your own rate: open Discover words and press Check my known words.".to_owned()
            } else {
                format!("“I know it” answers are weighted by spot checks in their band ({confirmed} of {checked} checked words remembered).")
            });
        }
        ui.add_space(8.);
        ui.heading("Distinct spellings");
        design::stats_table(
            ui,
            "word-knowledge-summary",
            &[
                (
                    "Marked known (self-report)",
                    p.total.self_reported.to_string(),
                ),
                ("Queued (new, never reviewed)", p.total.queued.to_string()),
                ("Learning", p.total.learning.to_string()),
                (
                    "Non-words and names excluded",
                    p.total.excluded.to_string(),
                ),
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
        Ok(ui.button("Coverage by level").clicked())
    }
    pub fn show(&mut self, ui: &mut Ui, lib: &Library) -> Result<bool> {
        self.update(lib)?;
        let p = self.cache.as_ref().unwrap();
        let mut changed = false;
        egui::ScrollArea::vertical().id_salt("word-coverage").show(ui,|ui|->Result<()> {
            ui.heading("Frequency-list positions");
            ui.label(egui::RichText::new(headline(&p.estimate)).strong());
            ui.weak(format!("All {} entries are included. Learning does not mean mastered.", frequency().lines().count()));
            ui.weak("Verb forms are grouped where the base form is unambiguous; other word forms remain separate.");
            for (i,band) in p.bands.iter().enumerate() {
                let estimate = &p.estimate.bands[i];
                ui.add_space(12.);
                ui.heading(band_label(i));
                ui.add(egui::ProgressBar::new(band.covered() as f32/band.total.max(1) as f32).text(format!("{} / {} positions assessed",band.covered(),band.total)));
                if let Some((mid, low, high)) = estimate.range {
                    ui.label(format!("Estimated known: ≈ {} of {} (95%: {}–{}) from {} checked words", thousands(mid), estimate.size, thousands(low), thousands(high), estimate.n));
                } else {
                    ui.weak(format!("Not sampled yet ({} of {MIN_BAND_SAMPLE} checked words needed): no estimate for these {} words; {:.1} known words counted one by one.", estimate.n, estimate.size, estimate.k));
                }
                band_table(ui,&format!("coverage-{i}"),band, estimate);
            }
            if p.outside.total>0 {
                ui.add_space(12.);ui.heading("Outside the frequency list");
                band_table(ui,"coverage-outside",&p.outside, &BandEstimate::default());
            }
            ui.add_space(12.);
            ui.weak("Discover asks words of each band in a fixed random order, so the answered words are a random sample of the band. A band's estimate is its size × the known share of its checked words, with a Wilson 95% interval. “I know it” answers are weighted by the band's spot-check results ((remembered + 1) / (checked + 2)); reviewed words by their current predicted recall. Only the active practice direction counts.");
            ui.weak("Review-based confirmation requires correct independent answers on two different study days since the last failure, and completion of learning. Likely remembered also requires a memory stability of at least 21 days or at least 90% predicted recall now, for every reviewed meaning and direction; unreviewed ones are not counted against the word.");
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
fn band_table(ui: &mut Ui, id: &str, b: &Band, e: &BandEstimate) {
    let mut rows = vec![
        ("Not checked", b.unchecked.to_string()),
        ("Non-words and names excluded", b.excluded.to_string()),
        ("Marked known (self-report)", b.self_reported.to_string()),
        ("Queued (new, never reviewed)", b.queued.to_string()),
        ("Learning / needs review", b.learning.to_string()),
        ("Likely remembered (review-based)", b.remembered.to_string()),
        (
            "Expected recall from confirmed words",
            format!("{:.1} words", b.expected),
        ),
        ("Awaiting a meaning", b.needs_meaning.to_string()),
    ];
    if e.claimed > 0 || e.checked > 0 {
        rows.push((
            "Spot checks: remembered / checked",
            format!(
                "{} / {} · “I know it” counts {:.0}%",
                e.confirmed,
                e.checked,
                e.calibration * 100.
            ),
        ));
    }
    design::stats_table(ui, id, &rows);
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
        for (i, w) in frequency().lines().take(40).enumerate() {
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
        assert_eq!(p.words.len(), 20000);
        assert_eq!(
            p.words
                .iter()
                .map(|w| &w.word)
                .collect::<HashSet<_>>()
                .len(),
            20000
        );
        assert_eq!(
            p.bands.iter().map(|b| b.total).collect::<Vec<_>>(),
            (0..crate::study::BAND_COUNT).map(|b| crate::study::band_range(b).len()).collect::<Vec<_>>()
        );
        assert_eq!(p.total.unchecked + p.total.excluded, 20000);
        db.execute(
            "INSERT INTO discovery_answers VALUES('you',0,0,1,1),('you',1,0,1,1),('i',0,1,2,1)",
            [],
        )?;
        let p = Profile::load(&db, now)?;
        assert_eq!(
            (p.total.self_reported, p.total.queued, p.total.learning, p.total.unchecked),
            (1, 1, 0, 19998 - p.total.excluded)
        );
        assert_eq!(p.bands[0].covered(), 2 + p.bands[0].excluded);
        assert!(item(&p, "i").needs_meaning);
        for b in p.bands {
            assert_eq!(
                b.unchecked + b.self_reported + b.queued + b.learning + b.remembered + b.excluded,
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
        // A newly added, unstudied meaning is no evidence against the word.
        card(&db, "other-sense", "you", now, 50.)?;
        db.execute("UPDATE cards SET reviews=0 WHERE id='other-sense'", [])?;
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "you").status, Status::Remembered);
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
        assert_eq!(today.bands.iter().map(|b| b.total).sum::<usize>(), 20000);
        Ok(())
    }
    #[test]
    fn wilson_interval_matches_reference_values() {
        let close = |(a, b): (f64, f64), (c, d): (f64, f64)| {
            assert!((a - c).abs() < 1e-4 && (b - d).abs() < 1e-4, "{a} {b}");
        };
        close(wilson(5., 10.), (0.236_6, 0.763_4));
        close(wilson(0., 10.), (0., 0.277_5));
        close(wilson(10., 10.), (0.722_5, 1.));
        close(wilson(81., 263.), (0.255_3, 0.366_2));
        assert_eq!(wilson(0., 0.), (0., 1.));
        // Fractional successes (probabilities) stay inside the interval.
        let (low, high) = wilson(7.3, 12.);
        assert!(low < 7.3 / 12. && 7.3 / 12. < high);
    }
    #[test]
    fn calibration_weights_self_reports_by_band_spot_checks() -> Result<()> {
        assert_eq!(calibration(0, 0), 0.8);
        assert_eq!(calibration(3, 4), 7. / 9.);
        assert_eq!(calibration(10, 10), 14. / 15.);
        let db = db()?;
        let now = Utc::now();
        let band: Vec<_> = frequency().lines().take(crate::study::band_range(0).len()).filter(|w| !is_excluded(w)).collect();
        // 20 known (4 of them checked: 3 remembered), 10 learn.
        for (i, w) in band.iter().take(30).enumerate() {
            db.execute(
                "INSERT INTO discovery_answers VALUES(?,0,?,?,1)",
                params![w, i >= 20, frequency_position(w).unwrap() as i64],
            )?;
        }
        for (i, w) in band.iter().take(4).enumerate() {
            db.execute("INSERT INTO known_checks VALUES(?,0,?,1)", params![w, i < 3])?;
        }
        // A failed check means the answer became "learn".
        db.execute("UPDATE discovery_answers SET learn=1 WHERE word=?", [band[3]])?;
        let p = Profile::load(&db, now)?;
        let b = &p.estimate.bands[0];
        assert_eq!((b.n, b.claimed, b.checked, b.confirmed), (30, 16, 4, 3));
        assert_eq!(b.calibration, 7. / 9.);
        let k = 3. + 16. * 7. / 9.;
        assert!((b.k - k).abs() < 1e-9);
        let size = band.len() as f64;
        let (mid, low, high) = b.range.unwrap();
        assert!((mid - size * k / 30.).abs() < 1e-9);
        let (l, h) = wilson(k, 30.);
        assert!((low - size * l).abs() < 1e-9 && (high - size * h).abs() < 1e-9);
        assert_eq!(item(&p, band[0]).sample, Sample::Confirmed);
        assert_eq!(item(&p, band[3]).sample, Sample::Unknown);
        assert_eq!(item(&p, band[5]).sample, Sample::Claimed);
        // Only the sampled band counts; the rest get no guess.
        assert_eq!((p.estimate.sampled, p.estimate.checked), (1, 30));
        assert!(p.estimate.bands[1..].iter().all(|b| b.range.is_none() && b.n == 0));
        assert!((p.estimate.known - mid).abs() < 1e-9);
        assert!(p.estimate.low <= mid && mid <= p.estimate.high);
        assert!(headline(&p.estimate).contains("based on 30 checked words in 1 band"));
        // Names and fragments are outside every denominator.
        assert_eq!(b.size, crate::study::band_range(0).len() - p.bands[0].excluded);
        let excluded: usize = p.bands.iter().map(|b| b.excluded).sum();
        // The bundled list is already curated (no names or fragments left).
        assert!(frequency().lines().all(|w| !is_excluded(w)));
        assert!(is_excluded("america") && is_excluded("mike"));
        assert_eq!(
            p.estimate.bands.iter().map(|b| b.size).sum::<usize>() + excluded,
            20000
        );
        Ok(())
    }
    #[test]
    fn self_reports_and_reviews_stay_in_their_own_direction() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        // Recognised in English → Russian only.
        db.execute("INSERT INTO discovery_answers VALUES('know',1,0,33,1)", [])?;
        // A card reviewed only in the Russian → English direction.
        card(&db, "card", "you", now, 50.)?;
        for (id, at) in [("1", now.timestamp() - 86400), ("2", now.timestamp())] {
            review(&db, id, "card", at, false, "Good", false)?;
        }
        let recall = Profile::load_for(&db, now, false)?;
        assert_eq!(item(&recall, "know").sample, Sample::None);
        assert_eq!(item(&recall, "know").status, Status::Unchecked);
        assert!(matches!(item(&recall, "you").sample, Sample::Reviewed(p) if p > 0.9));
        let recognition = Profile::load_for(&db, now, true)?;
        assert_eq!(item(&recognition, "know").sample, Sample::Claimed);
        assert_eq!(item(&recognition, "know").status, Status::SelfReported);
        assert_eq!(item(&recognition, "you").sample, Sample::None);
        assert_eq!(recall.estimate.bands[0].n, 1);
        assert_eq!(recognition.estimate.bands[0].n, 1);
        // One word is no sample: counted directly, not extrapolated.
        assert_eq!((recall.estimate.sampled, recall.estimate.bands[0].range), (0, None));
        assert!((recall.estimate.known - recall.estimate.direct).abs() < 1e-12);
        assert!(recall.estimate.direct > 0.9);
        // The active direction comes from the practice setting.
        db.execute("UPDATE presentation_settings SET reverse=1", [])?;
        assert!(Profile::load(&db, now)?.reverse);
        Ok(())
    }
    #[test]
    fn remembered_needs_confirmation_and_stability_or_current_recall() -> Result<()> {
        assert!(remembered(true, 21., 0.5));
        assert!(remembered(true, 5., 0.9));
        assert!(!remembered(true, 20.9, 0.89));
        assert!(!remembered(false, 100., 1.));
        let db = db()?;
        let now = Utc::now();
        card(&db, "card", "you", now, 50.)?;
        for (id, at) in [("1", now.timestamp() - 86400), ("2", now.timestamp())] {
            review(&db, id, "card", at, false, "Good", false)?;
        }
        // Around and past the due date recall dips below 90%, but a stable
        // memory stays remembered.
        let later = Profile::load(&db, now + chrono::Duration::days(60))?;
        assert!(item(&later, "you").expected < 0.9);
        assert_eq!(item(&later, "you").status, Status::Remembered);
        Ok(())
    }
    #[test]
    fn unreviewed_directions_do_not_zero_words_and_new_ones_are_queued() -> Result<()> {
        let db = db()?;
        let now = Utc::now();
        card(&db, "card", "you", now, 50.)?;
        for (id, at) in [("1", now.timestamp() - 86400), ("2", now.timestamp())] {
            review(&db, id, "card", at, false, "Good", false)?;
        }
        // "Learn" in the other direction, never reviewed there.
        db.execute("INSERT INTO discovery_answers VALUES('you',1,1,1,1)", [])?;
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "you").status, Status::Remembered);
        assert!(item(&p, "you").expected > 0.9);
        // Learn pressed, card saved, never reviewed: queued, not learning.
        card(&db, "fresh", "know", now, 1.)?;
        db.execute("UPDATE cards SET reviews=0 WHERE id='fresh'", [])?;
        db.execute("INSERT INTO discovery_answers VALUES('know',0,1,33,1)", [])?;
        let p = Profile::load(&db, now)?;
        assert_eq!(item(&p, "know").status, Status::Queued);
        assert_eq!(item(&p, "know").sample, Sample::Unknown);
        assert_eq!((p.total.queued, p.total.learning), (1, 0));
        Ok(())
    }
}
