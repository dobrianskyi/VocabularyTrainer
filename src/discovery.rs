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

const CATALOGUE: &str = include_str!("../assets/discovery.tsv");

fn next(lib: &Library, reverse: bool) -> Result<Option<Entry>> {
    let skipped = lib.db.prepare("SELECT word FROM cards UNION SELECT word FROM discovery_answers WHERE reverse=? OR learn=1")?
        .query_map([reverse], |r| r.get(0))?.collect::<rusqlite::Result<HashSet<String>>>()?;
    let knowledge = WordKnowledge::load(&lib.db)?;
    let mut entry: Option<Entry> = None;
    for line in CATALOGUE.lines() {
        let mut columns = line.split('\t');
        let word = columns.next().unwrap();
        if entry.as_ref().is_some_and(|e| e.word != word) {
            break;
        }
        if skipped.contains(word) {
            continue;
        }
        let (Some(pos), Some(gloss), Some(en), Some(ru), Some(credit)) = (
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
        ) else {
            continue;
        };
        if lib.support_words(en, word, &knowledge).is_none()
            || lib.lexicon.span(ru, gloss, true).is_none()
        {
            continue;
        }
        let target = lib.lexicon.span(en, word, false);
        if lib
            .lexicon
            .part_spans(en)
            .iter()
            .any(|(range, tag)| Some(range) == target.as_ref() && *tag != pos)
        {
            continue;
        }
        if let Some(e) = &mut entry {
            if e.meaning == gloss && e.pos == pos {
                e.examples.push((en.into(), ru.into(), credit.into()));
            }
            continue;
        }
        let ipa = lib
            .lexicon
            .entries(word)
            .iter()
            .find(|s| s.pos == pos && !s.ipa.is_empty())
            .map(|s| s.ipa.clone())
            .unwrap_or_default();
        entry = Some(Entry {
            word: word.into(),
            meaning: gloss.into(),
            en: en.into(),
            ru: ru.into(),
            credit: credit.into(),
            pos: pos.into(),
            pronunciation: ipa,
            rank: lib.displayed_rank(word),
            ..Default::default()
        });
    }
    Ok(entry)
}

fn record(lib: &Library, e: &Entry, reverse: bool, learn: bool) -> Result<()> {
    let tx =
        rusqlite::Transaction::new_unchecked(&lib.db, rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO discovery_answers(word,reverse,learn,rank,checked_at) VALUES(?,?,?,?,?)
        ON CONFLICT(word,reverse) DO UPDATE SET learn=max(learn,excluded.learn)",
        params![e.word, reverse, learn, e.rank, Utc::now().timestamp()],
    )?;
    if learn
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
}
impl Discovery {
    pub fn refresh(&mut self, lib: &Library, direction: bool) -> Result<()> {
        let new = next(lib, direction)?;
        let identity = |e: &Entry| (e.word.clone(), e.en.clone(), e.ru.clone());
        if self.reverse != direction
            || self.current.as_ref().map(identity) != new.as_ref().map(identity)
        {
            self.revealed = false;
        }
        self.reverse = direction;
        self.current = new;
        Ok(())
    }

    pub fn show(&mut self, ui: &mut Ui, lib: &Library) -> Result<bool> {
        let Some(e) = &self.current else {
            ui.heading("No more eligible words in this direction");
            ui.label("You can practise your saved words in Study or switch direction in Settings.");
            return Ok(false);
        };
        let height = (ui.available_height() - 70.).max(48.);
        egui::ScrollArea::vertical()
            .id_salt(("discover", &e.word, self.reverse))
            .auto_shrink([false, false])
            .max_height(height)
            .show(ui, |ui| {
                study::card(ui, lib, e, self.revealed, false, self.reverse);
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
            record(lib, e, self.reverse, learn)?;
            self.revealed = false;
            return Ok(true);
        }
        Ok(false)
    }
}

pub fn statistics(ui: &mut Ui, lib: &Library) -> Result<()> {
    let (tested, known, learn): (u32, u32, u32) = lib.db.query_row(
        "SELECT count(DISTINCT word),count(DISTINCT CASE WHEN learn=0 THEN word END),
        count(DISTINCT CASE WHEN learn=1 THEN word END) FROM discovery_answers",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut bands = [[(0u32, 0u32); 2]; 5];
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
    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.heading("Unique words");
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
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let cards = lib.rows()?;
        assert_eq!(cards.len(), 1);
        assert_eq!(
            (&cards[0].word, &cards[0].en, &cards[0].ru),
            (&original.word, &original.en, &original.ru)
        );
        assert_eq!((cards[0].views, cards[0].reviews), (0, 0));
        assert_ne!(next(&lib, true)?.unwrap().word, original.word);
        let tx = lib.db.unchecked_transaction()?;
        for band in 0..5 {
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
