use crate::{
    design,
    library::{Entry, Library, WordKnowledge},
    study,
};
use anyhow::Result;
use chrono::Utc;
use eframe::egui::{self, Ui};
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;


/// Discover moves on to the next band (level) after this many answered words
/// in a band; the user can keep sampling a band for a narrower estimate.
pub(crate) const BAND_SAMPLE: usize = 50;
pub(crate) const BANDS: usize = crate::study::BAND_COUNT;

/// FNV-1a 64: a stable pseudo-random key, identical on every device and version.
pub(crate) fn sample_key(word: &str) -> u64 {
    word.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    })
}
/// Vocabulary words of a band (fragments and names skipped) with their ranks,
/// in a fixed random order: whatever has been answered is a random sample.
pub(crate) fn band_order(band: usize) -> &'static [(&'static str, u32)] {
    static ORDER: std::sync::OnceLock<Vec<Vec<(&'static str, u32)>>> =
        std::sync::OnceLock::new();
    ORDER.get_or_init(|| {
        (0..BANDS)
            .map(|band| {
                let mut words: Vec<_> = crate::coverage::frequency()
                    .lines()
                    .enumerate()
                    .skip(crate::study::band_range(band).start)
                    .take(crate::study::band_range(band).len())
                    .filter(|(_, w)| !crate::coverage::is_excluded(w))
                    .map(|(i, w)| (w, (i + 1) as u32))
                    .collect();
                words.sort_by_key(|(w, rank)| (sample_key(w), *rank));
                words
            })
            .collect()
    })
    .get(band)
    .map_or(&[], Vec::as_slice)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BandProgress {
    pub answered: usize,
    pub size: usize,
}
fn accounted(lib: &Library, reverse: bool) -> Result<HashSet<String>> {
    Ok(lib.db.prepare("SELECT word FROM cards UNION SELECT word FROM discovery_answers WHERE reverse=? OR learn=1")?
        .query_map([reverse],|r|r.get::<_,String>(0))?.map(|r| r.map(|word| crate::coverage::frequency_head(&word).to_owned())).collect::<rusqlite::Result<HashSet<_>>>()?)
}
fn progress(skipped: &HashSet<String>) -> Vec<BandProgress> {
    (0..BANDS)
        .map(|band| {
            let order = band_order(band);
            BandProgress {
                answered: order.iter().filter(|(w, _)| skipped.contains(*w)).count(),
                size: order.len(),
            }
        })
        .collect()
}
/// The first band with fewer than BAND_SAMPLE answers; once every band has
/// its sample, the first band with words left.
pub(crate) fn auto_band(progress: &[BandProgress]) -> Option<usize> {
    progress
        .iter()
        .position(|p| p.answered < BAND_SAMPLE.min(p.size))
        .or_else(|| progress.iter().position(|p| p.answered < p.size))
}
fn choose_band(progress: &[BandProgress], pinned: Option<usize>) -> Option<usize> {
    pinned
        .filter(|&b| progress.get(b).is_some_and(|p| p.answered < p.size))
        .or_else(|| auto_band(progress))
}
struct Next {
    entry: Option<Entry>,
    band: Option<usize>,
    progress: Vec<BandProgress>,
}
fn next_in(lib: &Library, reverse: bool, pinned: Option<usize>) -> Result<Next> {
    let skipped = accounted(lib, reverse)?;
    let progress = progress(&skipped);
    let band = choose_band(&progress, pinned);
    let mut entry_found = None;
    if let Some(band) = band
        && let Some((word, rank)) = band_order(band).iter().find(|(w, _)| !skipped.contains(*w))
    {
        entry_found = Some(entry(lib, word, *rank, &WordKnowledge::load(&lib.db)?)?);
    }
    Ok(Next { entry: entry_found, band, progress })
}
#[cfg(test)]
fn next(lib: &Library, reverse: bool) -> Result<Option<Entry>> {
    Ok(next_in(lib, reverse, None)?.entry)
}

/// Up to `limit` "I know it" answers of a direction for a spot check: never
/// checked ones first, oldest answer first; then the longest-unchecked.
pub(crate) fn check_candidates(lib: &Library, reverse: bool, limit: usize) -> Result<Vec<(String, u32)>> {
    let mut stmt = lib.db.prepare(
        "SELECT d.word,d.rank FROM discovery_answers d
         LEFT JOIN known_checks k ON k.word=d.word AND k.reverse=d.reverse
         WHERE d.reverse=? AND d.learn=0
         ORDER BY k.checked_at IS NOT NULL,coalesce(k.checked_at,d.checked_at),d.rank,d.word",
    )?;
    let rows = stmt
        .query_map([reverse], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(w, _)| !crate::coverage::is_excluded(w))
        .take(limit)
        .collect())
}
/// Store a spot-check result. A word that was not remembered becomes a
/// "learn" answer with a study card, exactly as Discover's Learn button.
pub(crate) fn record_check(lib: &Library, e: &Entry, reverse: bool, remembered: bool) -> Result<()> {
    if !remembered {
        record(lib, e, reverse, true)?;
    }
    lib.db.execute(
        "INSERT INTO known_checks(word,reverse,remembered,checked_at) VALUES(?,?,?,?)
         ON CONFLICT(word,reverse) DO UPDATE SET remembered=excluded.remembered,checked_at=excluded.checked_at",
        params![e.word, reverse, remembered, Utc::now().timestamp()],
    )?;
    Ok(())
}

/// Every frequency item has an assessment prompt, even without a curated
/// sentence. Missing definitions remain explicit; no translation is invented.
fn entry(lib: &Library, word: &str, rank: u32, knowledge: &WordKnowledge) -> Result<Entry> {
    let rows = lib.authored_rows(word)?;
    if let Some((pos, meaning, en, ru)) = rows.first() {
        let credit = "VocabularyTrainer · authored example";
        return Ok(Entry {
            word: word.into(), meaning: meaning.clone(), pos: pos.clone(),
            en: en.clone(), ru: ru.clone(), credit: credit.into(), rank: Some(rank),
            examples: rows.iter().filter(|row| &row.0 == pos && &row.1 == meaning)
                .map(|row| (row.2.clone(), row.3.clone(), credit.into())).collect(),
            pronunciation: lib.ipa.get(word).unwrap_or_default(),
            ..Default::default()
        });
    }
    let supplement = crate::dictionary::text("glosses")
        .lines()
        .find_map(|line| {
            let mut c = line.split('\t');
            (c.next() == Some(word)).then(|| (c.next().unwrap(), c.next().unwrap()))
        });
    let mut result = Entry {
        word: word.into(),
        rank: Some(rank),
        pronunciation: lib.ipa.get(word).unwrap_or_default(),
        credit: "VocabularyTrainer · dictionary word pair".into(),
        ..Default::default()
    };
    if let Some((pos, meaning)) = supplement {
        result.pos = pos.into();
        result.meaning = meaning.into();
        if let Some(line) = crate::dictionary::text("glosses")
            .lines()
            .find(|l| l.split('\t').next() == Some(word))
        {
            let f: Vec<_> = line.split('\t').collect();
            if f.len() >= 5 {
                result.en = f[3].into();
                result.ru = f[4].into();
                result.credit = "VocabularyTrainer · authored example".into();
                result.examples =
                    vec![(result.en.clone(), result.ru.clone(), result.credit.clone())];
                return Ok(result);
            }
        }
    } else {
        let lemma = lib
            .lexicon
            .pos_lemma(word, Some("verb"))
            .or_else(|| lib.lexicon.pos_lemma(word, None))
            .unwrap_or(word);
        let senses = if lib.lexicon.entries(word).is_empty() {
            lib.lexicon.entries(lemma)
        } else {
            lib.lexicon.entries(word)
        };
        let order = |pos: &str| match pos {
            "pronoun" => 0,
            "determiner" | "article" => 1,
            "preposition" | "conjunction" => 2,
            "verb" => 3,
            "noun" => 4,
            _ => 5,
        };
        if let Some(sense) = senses
            .iter()
            .filter(|s| !s.meaning.is_empty())
            .min_by_key(|s| order(&s.pos))
        {
            result.meaning = if lemma != word && lib.lexicon.entries(word).is_empty() {
                format!("{} (форма от {lemma})", sense.meaning)
            } else {
                sense.meaning.clone()
            };
            result.pos = sense.pos.clone();
            if result.pronunciation.is_empty() {
                result.pronunciation = sense.ipa.clone();
            }
        }
    }
    if !result.meaning.is_empty() {
        result.en = if word == "i" { "I".into() } else { word.into() };
        result.ru = result.meaning.clone();
        lib.pick_sentence(&mut result, knowledge)?;
        if result.en.eq_ignore_ascii_case(&result.word)
            && crate::library::normalize(&result.ru) == crate::library::normalize(&result.meaning)
        {
            result.credit = "VocabularyTrainer · dictionary word pair".into();
        }
        result.examples = lib.curated_for_part(&result.word, &result.meaning,
                (!result.pos.is_empty()).then_some(result.pos.as_str()))?
            .map(|(en, ru)| (en, ru, "VocabularyTrainer · authored example".to_owned()))
            .collect();
        if result.examples.is_empty() {
            result.examples = vec![(result.en.clone(), result.ru.clone(), result.credit.clone())];
        }
    }
    Ok(result)
}

/// Complete earlier explicit learning requests when an offline definition becomes available.
pub(crate) fn complete_pending(lib: &Library) -> Result<()> {
    let pending = lib.db.prepare("SELECT word,reverse,rank FROM discovery_answers d WHERE learn=1 AND NOT EXISTS(SELECT 1 FROM cards c WHERE c.word=d.word)")?
        .query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?,r.get::<_,u32>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if pending.is_empty() {
        return Ok(());
    }
    let knowledge = WordKnowledge::load(&lib.db)?;
    for (word, reverse, rank) in pending {
        if crate::coverage::is_artifact(&word) {
            continue;
        }
        let e = entry(lib, &word, rank, &knowledge)?;
        if !e.meaning.trim().is_empty() && !e.en.is_empty() && !e.ru.is_empty() {
            record(lib, &e, reverse, true)?;
        }
    }
    Ok(())
}

pub(crate) fn record(lib: &Library, e: &Entry, reverse: bool, learn: bool) -> Result<()> {
    let mut selected = e.clone();
    if learn && !selected.meaning.trim().is_empty()
        && selected.en.eq_ignore_ascii_case(&selected.word)
        && crate::library::normalize(&selected.ru) == crate::library::normalize(&selected.meaning)
    {
        lib.pick_sentence(&mut selected, &WordKnowledge::load(&lib.db)?)?;
        if !selected.en.eq_ignore_ascii_case(&selected.word) {
            selected.examples = lib.curated_for_part(&selected.word, &selected.meaning,
                    (!selected.pos.is_empty()).then_some(selected.pos.as_str()))?
                .map(|(en, ru)| (en, ru, "VocabularyTrainer · authored example".to_owned()))
                .collect();
        }
    }
    let e = &selected;
    let tx =
        rusqlite::Transaction::new_unchecked(&lib.db, rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO discovery_answers(word,reverse,learn,rank,checked_at) VALUES(?,?,?,?,?)
        ON CONFLICT(word,reverse) DO UPDATE SET learn=max(learn,excluded.learn)",
        params![e.word, reverse, learn, e.rank, Utc::now().timestamp()],
    )?;
    if learn
        && !e.meaning.trim().is_empty()
        && e.pos != "artifact"
        && !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE word=?)",
            [&e.word],
            |r| r.get::<_, bool>(0),
        )?
    {
        let id = lib.save_in(&tx, e)?;
        tx.execute("INSERT OR IGNORE INTO dictionary_entries(word,meaning,pos,ipa,en,ru) VALUES(?,?,?,?,'','')",params![e.word,e.meaning,e.pos,e.pronunciation])?;
        for (en, ru, credit) in &e.examples {
            tx.execute(
                "INSERT OR IGNORE INTO lesson_examples(card,en,ru,credit) VALUES(?,?,?,?)",
                params![id, en, ru, credit],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Change an earlier answer from the Back button. "Learn" resumes a paused
/// card of the word or creates one; "I know it" pauses the word's cards that
/// were never reviewed (paused cards keep their history and sync).
pub(crate) fn revise(lib: &Library, e: &Entry, reverse: bool, learn: bool) -> Result<()> {
    lib.db.execute(
        "UPDATE discovery_answers SET learn=? WHERE word=? AND reverse=?",
        params![learn, e.word, reverse],
    )?;
    if learn {
        let resumed = lib
            .db
            .execute("UPDATE cards SET priority=0 WHERE word=? AND priority<0", [&e.word])?;
        if resumed == 0 {
            record(lib, e, reverse, true)?;
        }
    } else {
        lib.db.execute(
            "UPDATE cards SET priority=-1 WHERE word=? AND reviews=0 AND priority>=0",
            [&e.word],
        )?;
    }
    Ok(())
}

/// The `back`-th most recent answer in this direction (1 = the last one).
fn answered(lib: &Library, reverse: bool, back: usize) -> Result<Option<(Entry, bool)>> {
    let row: Option<(String, u32, bool)> = lib
        .db
        .query_row(
            "SELECT word,rank,learn FROM discovery_answers WHERE reverse=?
             ORDER BY checked_at DESC,rowid DESC LIMIT 1 OFFSET ?",
            params![reverse, back as i64 - 1],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((word, rank, learn)) = row else {
        return Ok(None);
    };
    Ok(Some((entry(lib, &word, rank, &WordKnowledge::load(&lib.db)?)?, learn)))
}

/// A quick test of earlier "I know it" answers; it creates no study card
/// unless a word is not remembered.
struct SpotCheck {
    words: Vec<Entry>,
    index: usize,
    revealed: bool,
    remembered: usize,
}

#[derive(Default)]
pub struct Discovery {
    current: Option<Entry>,
    revealed: bool,
    reverse: bool,
    meaning_draft: String,
    /// A band the user chose to keep sampling beyond BAND_SAMPLE answers.
    pinned: Option<usize>,
    band: Option<usize>,
    progress: Vec<BandProgress>,
    check: Option<SpotCheck>,
    known_answers: usize,
    /// 0 shows the next new word; k > 0 the k-th most recent answer, to fix it.
    back: usize,
    past: Option<(Entry, bool)>,
}
impl Discovery {
    pub fn refresh(&mut self, lib: &Library, direction: bool) -> Result<()> {
        let Next { entry: new, band, progress } = next_in(lib, direction, self.pinned)?;
        if self.pinned.is_some() && band != self.pinned {
            self.pinned = None;
        }
        self.band = band;
        self.progress = progress;
        self.known_answers = lib.db.query_row(
            "SELECT count(*) FROM discovery_answers WHERE reverse=? AND learn=0",
            [direction],
            |r| r.get::<_, i64>(0),
        )? as usize;
        if self.reverse != direction {
            self.check = None;
            self.back = 0;
            self.past = None;
        }
        let identity = |e: &Entry| (e.word.clone(), e.meaning.clone(), e.pos.clone());
        if self.reverse != direction
            || self.current.as_ref().map(identity) != new.as_ref().map(identity)
        {
            self.revealed = false;
            self.meaning_draft = new.as_ref().map_or(String::new(), |e| e.meaning.clone());
            self.current = new;
        }
        self.reverse = direction;
        Ok(())
    }

    fn start_check(&mut self, lib: &Library) -> Result<()> {
        let knowledge = WordKnowledge::load(&lib.db)?;
        let words = check_candidates(lib, self.reverse, 10)?
            .into_iter()
            .map(|(word, rank)| entry(lib, &word, rank, &knowledge))
            .collect::<Result<Vec<_>>>()?;
        self.check = Some(SpotCheck { words, index: 0, revealed: false, remembered: 0 });
        Ok(())
    }

    /// Band being sampled, how far the sample is, and how to change band.
    fn header(&mut self, ui: &mut Ui, lib: &Library) -> Result<bool> {
        let mut changed = false;
        if let Some(band) = self.band {
            let p = self.progress[band];
            let label = crate::coverage::band_label(band);
            if self.pinned == Some(band) || p.answered >= BAND_SAMPLE.min(p.size) {
                ui.label(format!(
                    "Sampling words {label} in random order · {} of {} checked",
                    p.answered, p.size
                ));
            } else {
                ui.label(format!(
                    "Sampling words {label} in random order · {} of {} for this band",
                    p.answered,
                    BAND_SAMPLE.min(p.size)
                ));
            }
        }
        ui.horizontal_wrapped(|ui| -> Result<()> {
            let mut pinned = self.pinned;
            let progress = self.progress.clone();
            let name = |b: usize| {
                let p = progress.get(b).copied().unwrap_or_default();
                format!("{} · {}/{}", crate::coverage::band_label(b), p.answered, p.size)
            };
            egui::ComboBox::from_id_salt("discover-band")
                .selected_text(pinned.map_or("Band: automatic".to_owned(), name))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut pinned, None, format!("Automatic (next band after {BAND_SAMPLE})"));
                    for (b, p) in progress.iter().enumerate() {
                        if p.answered < p.size {
                            ui.selectable_value(&mut pinned, Some(b), name(b));
                        }
                    }
                });
            // Once a band has its sample Discover moves on; keep going here.
            if pinned.is_none()
                && let Some(band) = self.band
                && band > 0
                && progress[band - 1].answered < progress[band - 1].size
                && ui
                    .button(format!("Keep sampling {}", crate::coverage::band_label(band - 1)))
                    .clicked()
            {
                pinned = Some(band - 1);
            }
            if pinned != self.pinned {
                self.pinned = pinned;
                self.current = None;
                self.refresh(lib, self.reverse)?;
            }
            if self.known_answers > 0 && ui.button("Check my known words").clicked() {
                self.start_check(lib)?;
                changed = true;
            }
            Ok(())
        })
        .inner?;
        Ok(changed)
    }

    fn show_check(&mut self, ui: &mut Ui, lib: &Library) -> Result<bool> {
        let reverse = self.reverse;
        let Some(check) = &mut self.check else {
            return Ok(false);
        };
        let Some(e) = check.words.get(check.index) else {
            ui.heading("Spot check finished");
            if check.words.is_empty() {
                ui.label("There are no “I know it” answers in this direction yet.");
            } else {
                ui.label(format!(
                    "Remembered {} of {}. Words you did not remember were added to Study; the vocabulary estimate now uses these results.",
                    check.remembered,
                    check.words.len()
                ));
            }
            if ui.add_sized([ui.available_width(), 52.], design::primary("Back to Discover")).clicked() {
                self.check = None;
                return Ok(true);
            }
            return Ok(false);
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "Spot check {} of {} · words you marked “I know it”",
                check.index + 1,
                check.words.len()
            ));
            if ui.button("Stop checking").clicked() {
                check.index = check.words.len();
            }
        });
        let height = (ui.available_height() - 70.).max(48.);
        egui::ScrollArea::vertical()
            .id_salt(("known-check", &e.word, reverse))
            .auto_shrink([false, false])
            .max_height(height)
            .show(ui, |ui| study::card(ui, lib, e, check.revealed, false, reverse, None));
        ui.separator();
        if !check.revealed {
            if ui.add_sized([ui.available_width(), 52.], design::primary("Show answer")).clicked() {
                check.revealed = true;
            }
            return Ok(false);
        }
        let mut answer = None;
        ui.columns(2, |cols| {
            let w = cols[0].available_width();
            if cols[0].add_sized([w, 52.], egui::Button::new("Didn't remember")).clicked() {
                answer = Some(false);
            }
            if cols[1].add_sized([w, 52.], design::primary("Remembered")).clicked() {
                answer = Some(true);
            }
        });
        if let Some(remembered) = answer {
            record_check(lib, e, reverse, remembered)?;
            check.remembered += usize::from(remembered);
            check.index += 1;
            check.revealed = false;
            return Ok(true);
        }
        Ok(false)
    }

    fn swap_example(&mut self, lib: &Library, direction: i8) -> Result<()> {
        let Some(e) = &mut self.current else {
            return Ok(());
        };
        if e.examples.len() < 2 {
            e.examples
                .extend(lib.example_alts(&e.word, &e.meaning, &e.context, &e.en, Some(&e.pos))?);
        }
        if e.examples.len() < 2 {
            return Ok(());
        }
        let current = e
            .examples
            .iter()
            .position(|(en, _, _)| en == &e.en)
            .unwrap_or(0);
        let next =
            (current as isize + direction as isize).rem_euclid(e.examples.len() as isize) as usize;
        let (en, ru, credit) = &e.examples[next];
        e.en.clone_from(en);
        e.ru.clone_from(ru);
        e.credit.clone_from(credit);
        Ok(())
    }

    pub fn show(&mut self, ui: &mut Ui, lib: &Library) -> Result<bool> {
        if self.check.is_some() {
            return self.show_check(ui, lib);
        }
        if self.header(ui, lib)? {
            return Ok(false);
        }
        ui.add_space(4.);
        // Back and forward through earlier answers, to fix a wrong mark.
        let mut step = 0i8;
        ui.horizontal(|ui| {
            if design::arrow_button(ui, -1, "Previous word: change its answer", true).clicked() {
                step = -1;
            }
            if design::arrow_button(ui, 1, "Next word", self.back > 0).clicked() {
                step = 1;
            }
            if let Some((_, learn)) = &self.past {
                ui.label(format!(
                    "Earlier answer {} · you chose “{}”",
                    self.back,
                    if *learn { "Learn this word" } else { "I know it" }
                ));
            }
        });
        if step != 0 {
            let back = if step < 0 { self.back + 1 } else { self.back - 1 };
            if back == 0 {
                self.back = 0;
                self.past = None;
            } else if let Some(past) = answered(lib, self.reverse, back)? {
                self.back = back;
                self.past = Some(past);
            }
            self.revealed = false;
        }
        if let Some((e, learn)) = self.past.clone() {
            return self.show_past(ui, lib, &e, learn);
        }
        let Some(e) = &self.current else {
            ui.heading("All words assessed in this direction".to_string());
            ui.label("Continue in Study to practise your saved words.");
            return Ok(false);
        };
        let dictionary_pair = e.en.eq_ignore_ascii_case(&e.word) || e.meaning.is_empty();
        let height = (ui.available_height() - 70.).max(48.);
        let mut swap = 0;
        egui::ScrollArea::vertical()
            .id_salt(("discover", &e.word, self.reverse))
            .auto_shrink([false, false])
            .max_height(height)
            .show(ui, |ui| {
                study::card(ui,lib,e,self.revealed,false,self.reverse,Some(&mut swap));
                if dictionary_pair && self.revealed {
                    ui.weak("A word pair is used when a matching sentence is unavailable. You can edit the Russian meaning before adding it to Study.");
                    #[cfg(target_os="android")]
                    crate::mobile::edit_field(ui,"Russian meaning",&mut self.meaning_draft,true);
                    #[cfg(not(target_os="android"))]
                    ui.add(egui::TextEdit::multiline(&mut self.meaning_draft).desired_rows(2).desired_width(ui.available_width()).hint_text("Russian meaning"));
                }

            });
        ui.separator();
        if !self.revealed {
            if ui
                .add_sized([ui.available_width(), 52.], design::primary("Show answer"))
                .clicked()
            {
                self.revealed = true;
            }
            return Ok(false);
        }
        let mut decision = None;
        ui.columns(2, |cols| {
            let w = cols[0].available_width();
            if cols[0]
                .add_sized([w, 52.], egui::Button::new("Learn this word"))
                .clicked()
            {
                decision = Some(true);
            }
            if cols[1]
                .add_sized([w, 52.], design::primary("I know it"))
                .clicked()
            {
                decision = Some(false);
            }
        });
        if let Some(learn) = decision {
            let mut chosen = e.clone();
            if dictionary_pair {
                chosen.meaning = self.meaning_draft.trim().to_owned();
                if chosen.meaning.is_empty() {
                    chosen.en.clear();
                    chosen.ru.clear();
                } else {
                    chosen.en = if chosen.word == "i" {
                        "I".into()
                    } else {
                        chosen.word.clone()
                    };
                    chosen.ru = chosen.meaning.clone();
                }
            }
            record(lib, &chosen, self.reverse, learn)?;
            self.revealed = false;
            return Ok(true);
        }
        if swap != 0 {
            self.swap_example(lib, swap)?;
            ui.ctx().request_repaint();
        }
        Ok(false)
    }
}

impl Discovery {
    /// An earlier answer: the card is open, the chosen button is highlighted,
    /// and either button changes the answer and moves on to the newer word.
    fn show_past(&mut self, ui: &mut Ui, lib: &Library, e: &Entry, learn: bool) -> Result<bool> {
        let height = (ui.available_height() - 70.).max(48.);
        egui::ScrollArea::vertical()
            .id_salt(("discover-past", &e.word, self.reverse))
            .auto_shrink([false, false])
            .max_height(height)
            .show(ui, |ui| {
                study::card(ui, lib, e, true, false, self.reverse, None);
            });
        ui.separator();
        let mut decision = None;
        ui.columns(2, |cols| {
            let w = cols[0].available_width();
            let button = |text, chosen| if chosen { design::primary(text) } else { egui::Button::new(text) };
            if cols[0].add_sized([w, 52.], button("Learn this word", learn)).clicked() {
                decision = Some(true);
            }
            if cols[1].add_sized([w, 52.], button("I know it", !learn)).clicked() {
                decision = Some(false);
            }
        });
        let Some(new) = decision else {
            return Ok(false);
        };
        if new != learn {
            revise(lib, e, self.reverse, new)?;
        }
        self.back -= 1;
        self.past = if self.back == 0 { None } else { answered(lib, self.reverse, self.back)? };
        Ok(true)
    }
}

fn totals(lib: &Library) -> Result<(u32, u32, u32)> {
    Ok(lib.db.query_row(
        "SELECT count(*),coalesce(sum(learn=0),0),coalesce(sum(learn=1),0)
         FROM (SELECT word,max(learn) AS learn FROM discovery_answers GROUP BY word)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?)
}

pub fn statistics(ui: &mut Ui, lib: &Library) -> Result<()> {
    let (tested, known, learn) = totals(lib)?;
    let mut bands = [[(0u32, 0u32); 2]; BANDS];
    let mut query = lib.db.prepare("SELECT rank,reverse,learn FROM discovery_answers")?;
    for row in query.query_map([], |r| {
        Ok((r.get::<_, u32>(0)?, r.get::<_, bool>(1)? as usize, r.get::<_, bool>(2)?))
    })? {
        let (rank, direction, learning) = row?;
        let band = study::band_index(Some(rank));
        if band < BANDS {
            let cell = &mut bands[band][direction];
            if learning { cell.1 += 1 } else { cell.0 += 1 }
        }
    }
    ui.heading("Unique words");
    ui.weak("A word marked for learning in either direction belongs to To study. Direction-specific results are shown below.");
    ui.label(format!(
        "{tested} checked · {known} marked known · {learn} sent to Study"
    ));
    for (direction, label) in ["Russian to English", "English to Russian"]
        .into_iter()
        .enumerate()
    {
        ui.add_space(10.);
        ui.heading(label);
        egui::Grid::new(("discovery-stats", direction))
            .striped(true)
            .show(ui, |ui| {
                ui.strong("Frequency");
                ui.strong("Known");
                ui.strong("To study");
                ui.end_row();
                for (band, counts) in bands.iter().enumerate() {
                    ui.label(study::BANDS[band].0);
                    ui.label(counts[direction].0.to_string());
                    ui.label(counts[direction].1.to_string());
                    ui.end_row();
                }
            });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dictionary_fallback_finds_lessons_before_showing_word_pair() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vt-discovery-lesson-{}", std::process::id()));
        let lib = Library::open(&dir)?;
        let e = entry(&lib, "dogmatism", 1, &WordKnowledge::load(&lib.db)?)?;
        assert_ne!(e.en, e.word);
        assert!(e.en.contains("Dogmatism") || e.en.contains("dogmatism"));
        drop(lib);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn edited_word_pair_is_enriched_before_saving() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vt-discovery-pair-{}", std::process::id()));
        let lib = Library::open(&dir)?;
        let item = Entry { word: "means".into(), meaning: "способ".into(),
            en: "means".into(), ru: "способ".into(), pos: "noun".into(), rank: Some(1),
            examples: vec![("means".into(), "способ".into(), "dictionary".into())], ..Default::default() };
        record(&lib, &item, false, true)?;
        let saved = lib.rows()?.into_iter().find(|e| e.word == "means").unwrap();
        assert_eq!(saved.en, "Email is a convenient means of communication.");
        assert!(saved.examples.iter().all(|(en, _, _)| en != "means"));
        drop(lib);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn authored_capitalized_headwords_are_found_without_changing_examples() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vt-authored-case-{}", std::process::id()));
        let lib = Library::open(&dir)?;
        let knowledge = WordKnowledge::load(&lib.db)?;
        let e = entry(&lib, "cctv", 1, &knowledge)?;
        assert_eq!(e.meaning, "видеонаблюдение");
        assert_eq!(e.en, "The shop uses CCTV to deter theft.");
        assert_eq!(lib.curated("cctv", "видеонаблюдение")?.next().unwrap().0, e.en);
        drop(lib);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn authored_examples_are_selected_and_saved() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vt-authored-discovery-{}", std::process::id()));
        let lib = Library::open(&dir)?;
        let word = "know";
        let e = entry(&lib, word, 33, &WordKnowledge::load(&lib.db)?)?;
        assert_eq!(e.en, "Do you know the name of this song?");
        assert_eq!(e.examples.len(), 2);
        record(&lib, &e, false, true)?;
        let total: i64 = lib.db.query_row("SELECT count(*) FROM lesson_examples", [], |r| r.get(0))?;
        assert_eq!(total, 2);
        drop(lib);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn browsing_examples_and_decisions_survive_refresh_and_restart() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("vt-discovery-decisions-{}", std::process::id()));
        let lib = Library::open(&dir)?;
        let mut discovery = Discovery::default();
        discovery.refresh(&lib, false)?;
        let original = discovery.current.clone().unwrap();
        // Reopening a screen or revealing an answer is not a knowledge claim.
        discovery.revealed = true;
        discovery.refresh(&lib, false)?;
        assert_eq!(
            lib.db
                .query_row("SELECT count(*) FROM discovery_answers", [], |r| r
                    .get::<_, i64>(0))?,
            0
        );
        // Use a second real sentence for the same meaning to exercise both arrows.
        let alternative = ("You look happy today.".to_owned(), "Сегодня ты выглядишь счастливым.".to_owned(), "test".to_owned());
        discovery.current.as_mut().unwrap().examples = vec![
            (
                original.en.clone(),
                original.ru.clone(),
                original.credit.clone(),
            ),
            alternative.clone(),
        ];
        discovery.swap_example(&lib, 1)?;
        discovery.refresh(&lib, false)?;
        assert!(discovery.revealed);
        assert_eq!(discovery.current.as_ref().unwrap().en, alternative.0);
        discovery.swap_example(&lib, -1)?;
        assert_eq!(discovery.current.as_ref().unwrap().en, original.en);
        assert_eq!(
            lib.db
                .query_row("SELECT count(*) FROM discovery_answers", [], |r| r
                    .get::<_, i64>(0))?,
            0
        );
        record(&lib, discovery.current.as_ref().unwrap(), false, false)?;
        record(&lib, discovery.current.as_ref().unwrap(), false, false)?;
        discovery.refresh(&lib, false)?;
        assert!(!discovery.revealed);
        assert_ne!(discovery.current.as_ref().unwrap().word, original.word);
        discovery.swap_example(&lib, 1)?;
        let learning = discovery.current.clone().unwrap();
        record(&lib, &learning, false, true)?;
        drop(lib);
        let lib = Library::open(&dir)?;
        let counts: (i64, i64, i64) = lib.db.query_row(
            "SELECT count(DISTINCT word),count(DISTINCT CASE WHEN learn=0 THEN word END),
            count(DISTINCT CASE WHEN learn=1 THEN word END) FROM discovery_answers",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(counts, (2, 1, 1));
        let cards = lib.rows()?;
        assert_eq!(cards.len(), 1);
        assert_eq!(
            (&cards[0].word, &cards[0].en, &cards[0].ru),
            (&learning.word, &learning.en, &learning.ru)
        );
        let unseen = next(&lib, false)?.unwrap();
        assert_ne!(unseen.word, original.word);
        assert_ne!(unseen.word, learning.word);
        drop(lib);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn both_directions_and_frequency_progression() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vt-discovery-{}", std::process::id()));
        let lib = Library::open(&dir)?;
        let original = next(&lib, false)?.unwrap();
        assert!(original.rank.unwrap() as usize <= study::band_range(0).end);
        assert!(!original.pronunciation.is_empty() || lib.ipa.contains_key(&original.word));
        assert!(!original.credit.is_empty());
        record(&lib, &original, false, false)?;
        assert_ne!(next(&lib, false)?.unwrap().word, original.word);
        assert_eq!(next(&lib, true)?.unwrap().word, original.word);
        record(&lib, &original, true, true)?;
        record(&lib, &original, true, true)?;
        assert_eq!(totals(&lib)?, (1, 0, 1));
        let cards = lib.rows()?;
        assert_eq!(cards.len(), 1);
        assert_eq!(
            (&cards[0].word, &cards[0].en, &cards[0].ru),
            (&original.word, &original.en, &original.ru)
        );
        assert_eq!((cards[0].views, cards[0].reviews), (0, 0));
        assert_ne!(next(&lib, true)?.unwrap().word, original.word);
        let tx = lib.db.unchecked_transaction()?;
        for band in 0..BANDS {
            let candidate = next(&lib, false)?.unwrap();
            assert_eq!(study::band_index(candidate.rank), band);
            for word in crate::coverage::frequency()
                .lines()
                .skip(study::band_range(band).start)
                .take(study::band_range(band).len())
            {
                tx.execute(
                    "INSERT OR IGNORE INTO discovery_answers VALUES(?,0,0,?,1)",
                    params![word, lib.displayed_rank(word)],
                )?;
            }
        }
        assert!(next(&lib, false)?.is_none());
        tx.commit()?;
        drop(lib);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    #[test]
    fn every_frequency_item_has_a_prompt_and_an_exact_rank() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-all-frequency-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let knowledge = WordKnowledge::load(&lib.db)?;
        let mut bands = [0; BANDS];
        let mut no_definition = 0;
        for (i, word) in crate::coverage::frequency().lines().enumerate() {
            let e = entry(&lib, word, (i + 1) as u32, &knowledge)?;
            assert_eq!(e.word, word);
            assert_eq!(e.rank, Some((i + 1) as u32));
            if e.meaning.is_empty() {
                no_definition += 1;
            } else {
                assert!(!e.en.is_empty() && !e.ru.is_empty(), "{word}");
            }
            bands[study::band_index(Some((i + 1) as u32))] += 1;
        }
        assert!((0..BANDS).all(|b| bands[b] == study::band_range(b).len()));
        eprintln!("Full frequency prompts: 20000; missing offline definitions: {no_definition}");
        // Some words have no offline translation and remain explicitly pending.
        assert!(no_definition < 20000);
        // Previously omitted function words now have correct dedicated prompts.
        let the = entry(&lib, "the", 3, &knowledge)?;
        assert_eq!(the.pos, "article");
        assert!(the.meaning.contains("артикль"));
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn missing_sentences_do_not_advance_past_unchecked_items() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("vt-no-frequency-gaps-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let first = next(&lib, false)?.unwrap();
        let (word, rank) = band_order(0)[0];
        assert_eq!((first.word.as_str(), first.rank), (word, Some(rank)));
        let tx = lib.db.unchecked_transaction()?;
        for (i, word) in crate::coverage::frequency()
            .lines()
            .take(study::band_range(0).len())
            .enumerate()
            .filter(|(_, w)| *w != first.word)
        {
            tx.execute(
                "INSERT INTO discovery_answers VALUES(?,0,0,?,1)",
                params![word, (i + 1) as i64],
            )?;
        }
        tx.commit()?;
        // Pinned to the first band, the one unchecked word there still comes.
        assert_eq!(next_in(&lib, false, Some(0))?.entry.unwrap().rank, first.rank);
        record(&lib, &first, false, false)?;
        let following = next(&lib, false)?.unwrap();
        assert_eq!(following.word, band_order(1)[0].0);
        assert!(following.rank.unwrap() as usize > study::band_range(0).end);
        let p = crate::coverage::Profile::load(&lib.db, Utc::now())?;
        assert_eq!(p.bands[0].covered(), study::band_range(0).len());
        assert_eq!(p.bands[1].covered(), 0);
        assert_eq!(next(&lib, true)?.unwrap().rank, first.rank); // independent reverse self-assessment
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn missing_definition_can_be_marked_then_completed_without_losing_the_decision() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("vt-missing-definition-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let mut e = Entry {
            word: "unlisted-example-word".into(),
            rank: Some(5001),
            ..Default::default()
        };
        record(&lib, &e, false, true)?;
        assert!(lib.rows()?.is_empty());
        drop(lib);
        let lib = Library::open(&root)?;
        let p = crate::coverage::Profile::load(&lib.db, Utc::now())?;
        let w = p.words.iter().find(|w| w.word == e.word).unwrap();
        assert!(w.needs_meaning);
        assert_eq!(w.status, crate::coverage::Status::Queued);
        e.meaning = "значение пользователя".into();
        e.en = e.word.clone();
        e.ru = e.meaning.clone();
        record(&lib, &e, false, true)?;
        record(&lib, &e, false, true)?;
        assert_eq!(lib.rows()?.len(), 1);
        let p = crate::coverage::Profile::load(&lib.db, Utc::now())?;
        let w = p.words.iter().find(|w| w.word == e.word).unwrap();
        assert!(!w.needs_meaning);
        assert_eq!(w.status, crate::coverage::Status::Queued);
        assert_eq!(p.outside.covered(), 1);
        assert_eq!(p.total.expected, 0.);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn band_order_is_a_fixed_shuffle_of_the_vocabulary_in_each_band() {
        // The key must never change: earlier answers define the sample.
        assert_eq!(sample_key(""), 0xcbf29ce484222325);
        assert_eq!(sample_key("a"), 0xaf63dc4c8601ec8c);
        for band in 0..BANDS {
            let order = band_order(band);
            let mut sorted: Vec<_> = order.iter().map(|(_, r)| *r).collect();
            sorted.sort();
            let expected: Vec<_> = crate::coverage::frequency()
                .lines()
                .enumerate()
                .skip(study::band_range(band).start)
                .take(study::band_range(band).len())
                .filter(|(_, w)| !crate::coverage::is_excluded(w))
                .map(|(i, _)| (i + 1) as u32)
                .collect();
            assert_eq!(sorted, expected, "band {band}");
            assert!(order.iter().all(|(w, r)| crate::coverage::frequency_position(w) == Some(*r as usize)));
            assert!(order.windows(2).all(|p| sample_key(p[0].0) <= sample_key(p[1].0)));
        }
        // Shuffled, not in rank order, and the same on every call.
        assert!(band_order(0).iter().take(20).any(|(_, r)| *r > 100));
        assert_eq!(band_order(0).as_ptr(), band_order(0).as_ptr());
        // Names and fragments are never asked.
        assert!((0..BANDS).all(|b| band_order(b).iter().all(|(w, _)| !crate::coverage::is_excluded(w))));
    }
    #[test]
    fn discover_moves_on_after_a_sample_and_can_keep_sampling_a_band() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-band-sample-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for (word, rank) in band_order(0).iter().take(BAND_SAMPLE - 1) {
            lib.db.execute("INSERT INTO discovery_answers VALUES(?,0,0,?,1)", params![word, rank])?;
        }
        let n = next_in(&lib, false, None)?;
        assert_eq!((n.band, n.progress[0].answered), (Some(0), BAND_SAMPLE - 1));
        let (word, rank) = band_order(0)[BAND_SAMPLE - 1];
        assert_eq!(n.entry.unwrap().word, word);
        // A card counts as answered: Learn on a video word, for example.
        lib.db.execute("INSERT INTO discovery_answers VALUES(?,0,1,?,1)", params![word, rank])?;
        let n = next_in(&lib, false, None)?;
        assert_eq!(n.band, Some(1));
        assert_eq!(n.entry.unwrap().word, band_order(1)[0].0);
        let n = next_in(&lib, false, Some(0))?;
        assert_eq!(n.band, Some(0));
        assert_eq!(n.entry.unwrap().word, band_order(0)[BAND_SAMPLE].0);
        // The other direction keeps its own sample, except for "learn".
        let n = next_in(&lib, true, None)?;
        assert_eq!((n.band, n.progress[0].answered), (Some(0), 1));
        let mut discovery = Discovery { pinned: Some(0), ..Default::default() };
        discovery.refresh(&lib, false)?;
        assert_eq!(discovery.band, Some(0));
        assert_eq!(discovery.known_answers, BAND_SAMPLE - 1);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn spot_check_takes_oldest_known_words_and_a_failure_creates_a_learn_card() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-known-check-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.db.execute(
            "INSERT INTO discovery_answers VALUES('know',0,0,33,20),('time',0,0,62,10),
             ('think',0,0,40,30),('think',1,0,40,5),('want',0,1,41,1)",
            [],
        )?;
        let words = |reverse| -> Result<Vec<String>> {
            Ok(check_candidates(&lib, reverse, 10)?.into_iter().map(|w| w.0).collect())
        };
        assert_eq!(words(false)?, ["time", "know", "think"]);
        assert_eq!(words(true)?, ["think"]);
        let knowledge = WordKnowledge::load(&lib.db)?;
        let time = entry(&lib, "time", 62, &knowledge)?;
        record_check(&lib, &time, false, true)?;
        assert!(lib.rows()?.is_empty());
        let know = entry(&lib, "know", 33, &knowledge)?;
        record_check(&lib, &know, false, false)?;
        let cards = lib.rows()?;
        assert_eq!(cards.len(), 1);
        assert_eq!((cards[0].word.as_str(), cards[0].reviews), ("know", 0));
        let learn: bool = lib.db.query_row(
            "SELECT learn FROM discovery_answers WHERE word='know' AND reverse=0", [], |r| r.get(0))?;
        assert!(learn);
        // Checked words go to the back; the failed one is no longer "known".
        assert_eq!(words(false)?, ["think", "time"]);
        let p = crate::coverage::Profile::load(&lib.db, Utc::now())?;
        let b = &p.estimate.bands[0];
        assert_eq!((b.checked, b.confirmed, b.claimed), (2, 1, 1));
        assert_eq!(b.calibration, 5. / 7.);
        // Rechecking replaces the result.
        record_check(&lib, &time, false, true)?;
        let checks: i64 = lib.db.query_row("SELECT count(*) FROM known_checks", [], |r| r.get(0))?;
        assert_eq!(checks, 2);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn back_reaches_earlier_answers_and_a_changed_answer_pauses_or_creates_the_card() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-discover-back-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let knowledge = WordKnowledge::load(&lib.db)?;
        let want = entry(&lib, "want", 41, &knowledge)?;
        record(&lib, &want, false, true)?;
        lib.db.execute("UPDATE discovery_answers SET checked_at=1", [])?;
        let time = entry(&lib, "time", 62, &knowledge)?;
        record(&lib, &time, false, false)?;
        let (last, learn) = answered(&lib, false, 1)?.unwrap();
        assert_eq!((last.word.as_str(), learn), ("time", false));
        let (first, learn) = answered(&lib, false, 2)?.unwrap();
        assert_eq!((first.word.as_str(), learn), ("want", true));
        assert!(answered(&lib, false, 3)?.is_none());
        // "want" was marked by mistake: the card is paused, not deleted.
        revise(&lib, &first, false, false)?;
        let paused = |word: &str| -> Result<bool> {
            Ok(lib.db.query_row("SELECT priority<0 FROM cards WHERE word=?", [word], |r| r.get(0))?)
        };
        assert!(paused("want")?);
        // Learning it after all resumes the same card; "time" gets a new one.
        revise(&lib, &first, false, true)?;
        assert!(!paused("want")?);
        revise(&lib, &last, false, true)?;
        assert!(!paused("time")?);
        let learn: i64 = lib.db.query_row("SELECT sum(learn) FROM discovery_answers", [], |r| r.get(0))?;
        assert_eq!(learn, 2);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
