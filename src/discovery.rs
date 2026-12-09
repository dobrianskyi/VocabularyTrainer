use crate::{
    design,
    library::{Entry, Library, WordKnowledge},
    study,
};
use anyhow::Result;
use chrono::Utc;
use eframe::egui::{self, Ui};
use rusqlite::params;
use std::collections::HashSet;


fn accounted(lib: &Library, reverse: bool) -> Result<HashSet<String>> {
    Ok(lib.db.prepare("SELECT word FROM cards UNION SELECT word FROM discovery_answers WHERE reverse=? OR learn=1")?
        .query_map([reverse],|r|r.get::<_,String>(0))?.map(|r| r.map(|word| crate::coverage::frequency_head(&word).to_owned())).collect::<rusqlite::Result<HashSet<_>>>()?)
}
fn next(lib: &Library, reverse: bool) -> Result<Option<Entry>> {
    let skipped = accounted(lib, reverse)?;
    let knowledge = WordKnowledge::load(&lib.db)?;
    for (i, word) in crate::coverage::FREQUENCY
        .lines()
        .enumerate()
    {
        if !skipped.contains(word) && !crate::coverage::is_artifact(word) {
            return Ok(Some(entry(lib, word, (i + 1) as u32, &knowledge)?));
        }
    }
    Ok(None)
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
            pronunciation: lib.ipa.get(word).cloned().unwrap_or_default(),
            ..Default::default()
        });
    }
    let supplement = include_str!("../assets/frequency-glosses.tsv")
        .lines()
        .find_map(|line| {
            let mut c = line.split('\t');
            (c.next() == Some(word)).then(|| (c.next().unwrap(), c.next().unwrap()))
        });
    let mut result = Entry {
        word: word.into(),
        rank: Some(rank),
        pronunciation: lib.ipa.get(word).cloned().unwrap_or_default(),
        credit: "VocabularyTrainer · dictionary word pair".into(),
        ..Default::default()
    };
    if let Some((pos, meaning)) = supplement {
        result.pos = pos.into();
        result.meaning = meaning.into();
        if let Some(line) = include_str!("../assets/frequency-glosses.tsv")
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

#[derive(Default)]
pub struct Discovery {
    current: Option<Entry>,
    revealed: bool,
    reverse: bool,
    meaning_draft: String,
}
impl Discovery {
    pub fn refresh(&mut self, lib: &Library, direction: bool) -> Result<()> {
        let new = next(lib, direction)?;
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
    let mut bands = [[(0u32, 0u32); 2]; 11];
    let mut query = lib.db.prepare(
        "SELECT (rank-1)/1000,reverse,count(*),sum(learn) FROM discovery_answers GROUP BY 1,2",
    )?;
    for row in query.query_map([], |r| {
        Ok((
            r.get::<_, u32>(0)?,
            r.get::<_, u32>(1)?,
            r.get::<_, u32>(2)?,
            r.get::<_, u32>(3)?,
        ))
    })? {
        let (band, direction, total, learning) = row?;
        bands[band as usize][direction as usize] = (total - learning, learning);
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
        assert!(original.rank.unwrap() <= 1000);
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
        for band in 0..11 {
            let candidate = next(&lib, false)?.unwrap();
            assert_eq!(study::band_index(candidate.rank), band);
            for word in include_str!("../assets/english-frequency.txt")
                .lines()
                .skip(1000 * band)
                .take(1000)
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
        let mut bands = [0; 11];
        let mut no_definition = 0;
        for (i, word) in crate::coverage::FREQUENCY.lines().enumerate() {
            let e = entry(&lib, word, (i + 1) as u32, &knowledge)?;
            assert_eq!(e.word, word);
            assert_eq!(e.rank, Some((i + 1) as u32));
            if e.meaning.is_empty() {
                no_definition += 1;
            } else {
                assert!(!e.en.is_empty() && !e.ru.is_empty(), "{word}");
            }
            bands[i / 1000] += 1;
        }
        assert_eq!(&bands[..10], &[1000; 10]);
        assert_eq!(bands[10], 243);
        eprintln!("Full frequency prompts: 10243; missing offline definitions: {no_definition}");
        // Some words have no offline translation and remain explicitly pending.
        assert!(no_definition < 10243);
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
        assert_eq!((&first.word, first.rank), (&"you".to_owned(), Some(1)));
        let tx = lib.db.unchecked_transaction()?;
        for (i, word) in crate::coverage::FREQUENCY
            .lines()
            .take(1000)
            .enumerate()
            .skip(1)
        {
            tx.execute(
                "INSERT INTO discovery_answers VALUES(?,0,0,?,1)",
                params![word, (i + 1) as i64],
            )?;
        }
        tx.commit()?;
        assert_eq!(next(&lib, false)?.unwrap().rank, Some(1));
        record(&lib, &first, false, false)?;
        assert_eq!(next(&lib, false)?.unwrap().rank, Some(1001));
        let p = crate::coverage::Profile::load(&lib.db, Utc::now())?;
        assert_eq!(p.bands[0].covered(), 1000);
        assert_eq!(p.bands[1].covered(), 0);
        assert_eq!(next(&lib, true)?.unwrap().rank, Some(1)); // independent reverse self-assessment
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
        assert_eq!(w.status, crate::coverage::Status::Learning);
        e.meaning = "значение пользователя".into();
        e.en = e.word.clone();
        e.ru = e.meaning.clone();
        record(&lib, &e, false, true)?;
        record(&lib, &e, false, true)?;
        assert_eq!(lib.rows()?.len(), 1);
        let p = crate::coverage::Profile::load(&lib.db, Utc::now())?;
        let w = p.words.iter().find(|w| w.word == e.word).unwrap();
        assert!(!w.needs_meaning);
        assert_eq!(w.status, crate::coverage::Status::Learning);
        assert_eq!(p.outside.covered(), 1);
        assert_eq!(p.total.expected, 0.);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
