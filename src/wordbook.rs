//! The dictionary page: type an English or a Russian word and see the
//! translation, pronunciation, verb forms and the authored examples.
//! English finds the word itself, its base form (went: go) and words that
//! start with the letters typed; Russian finds every English word whose
//! meaning contains that Russian word in any form (собаки → собака → dog).
use crate::library::{Library, normalize};
use crate::study::{BANDS, band_badge, band_index, english_job};
use eframe::egui::{self, Align, RichText, Ui};
use std::collections::HashMap;

const MAX_HITS: usize = 40;

fn russian_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphabetic() || c == '-'))
        .filter(|t| !t.is_empty())
}

/// A Russian word with all its dictionary forms (собаки → собака).
fn forms(lib: &Library, token: &str) -> Vec<String> {
    let mut all = lib.lexicon.ru_lemmas(token);
    all.push(token.to_owned());
    all.sort();
    all.dedup();
    all
}

fn is_russian(text: &str) -> bool {
    text.chars().any(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'))
}

/// A word as written in the dictionary and its authored meanings with
/// examples, in file order (tables built by build-dictionary-db.py).
fn authored(lib: &Library, key: &str) -> Option<(String, Vec<CardMeaning>)> {
    let db = lib.dictionary_db();
    let word: String = db
        .query_row("SELECT word FROM dict_words WHERE key=?", [key], |r| r.get(0))
        .ok()?;
    let mut stmt = db
        .prepare_cached("SELECT pos,meaning,en,ru FROM examples WHERE word=?1 COLLATE NOCASE AND source IN (0,2) AND pos<>'artifact' ORDER BY source,id")
        .ok()?;
    let rows = stmt
        .query_map([&word], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))
        .ok()?;
    let mut meanings: Vec<CardMeaning> = Vec::new();
    for (pos, meaning, en, ru) in rows.flatten() {
        match meanings.iter_mut().find(|m| m.0 == pos && m.1 == meaning) {
            Some(m) => m.2.push((en, ru)),
            None => meanings.push((pos, meaning, vec![(en, ru)])),
        }
    }
    Some((word, meanings))
}

/// A sense chosen on a card: the star toggles study; the 1 icon (`first`)
/// puts it at the front of the new-card queue or, if it is there, back.
pub struct Pick {
    pub word: String,
    pub meaning: String,
    pub first: bool,
}

/// One line of the result list.
#[derive(Clone)]
struct Hit {
    word: String,
    note: String,
}

/// Part of speech, meaning and its (English, Russian) examples.
type CardMeaning = (String, String, Vec<(String, String)>);

struct Card {
    word: String,
    /// The inflected form typed, when the card is for its base (went → go).
    asked: Option<String>,
    ipa: Option<(String, Option<String>)>,
    band: usize,
    /// Authored meanings with examples, or dictionary senses for other words.
    meanings: Vec<CardMeaning>,
    /// Further dictionary senses, shown folded.
    other: Vec<(String, String)>,
    /// The main meaning in the key tenses, shown folded.
    tenses: Vec<crate::library::TenseExample>,
}

impl Card {
    fn build(lib: &Library, word: &str) -> Self {
        let key = normalize(word);
        let senses = lib.lexicon.entries(&key);
        let authored = authored(lib, &key);
        let meanings: Vec<_> = match &authored {
            Some((_, m)) => m.clone(),
            None => senses.iter().map(|s| (s.pos.clone(), s.meaning.clone(), vec![])).collect(),
        };
        let shown: Vec<String> = meanings
            .iter()
            .flat_map(|(_, m, _)| m.split([',', ';']).map(normalize))
            .collect();
        let other = if authored.is_some() {
            senses
                .iter()
                .filter(|s| !s.meaning.split([',', ';']).map(normalize).all(|v| shown.contains(&v)))
                .take(12)
                .map(|s| (s.pos.clone(), s.meaning.clone()))
                .collect()
        } else {
            vec![]
        };
        let ipa = senses
            .iter()
            .map(|s| s.ipa.clone())
            .find(|s| !s.is_empty())
            .or_else(|| lib.ipa.get(&key))
            .map(|ipa| lib.reading(&key, &ipa));
        let tenses = meanings
            .first()
            .and_then(|(_, m, _)| lib.tense_examples(&key, m).ok())
            .unwrap_or_default();
        Card {
            word: authored.map_or_else(|| key.clone(), |(w, _)| w),
            asked: None,
            tenses,
            ipa,
            band: band_index(lib.displayed_rank(&key)),
            meanings,
            other,
        }
    }

    fn show(&self, ui: &mut Ui, lib: &Library) -> Option<Pick> {
        let mut pick = None;
        let (band, color) = BANDS[self.band];
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&self.word).size(26.).strong());
            ui.with_layout(egui::Layout::right_to_left(Align::Center).with_main_wrap(true), |ui| {
                band_badge(ui, band, color);
                if let Some((ipa, russian)) = &self.ipa {
                    crate::study::pronunciation(ui, ipa, russian.as_deref(), 17.);
                }
            });
        });
        if let Some(asked) = &self.asked {
            ui.weak(format!("{asked} is a form of {}", self.word));
        }
        if self.meanings.is_empty() {
            ui.weak("No dictionary entry · Нет в словаре");
        }
        let mut tables: Vec<Vec<String>> = Vec::new();
        for (pos, meaning, examples) in &self.meanings {
            ui.separator();
            ui.horizontal(|ui| {
                let label = if pos == "phraseologicalUnit" { "expression" } else { pos.as_str() };
                crate::study::part_label(
                    ui,
                    label,
                    crate::study::part_color(label).unwrap_or(ui.visuals().text_color()),
                );
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    let priority: Option<i8> = lib
                        .db
                        .query_row(
                            "SELECT priority FROM cards WHERE word=? AND meaning=?",
                            rusqlite::params![normalize(&self.word), normalize(meaning)],
                            |r| r.get(0),
                        )
                        .ok();
                    let saved = priority.is_some_and(|p| p >= 0);
                    if crate::word_hover::star_button(ui, saved).clicked() {
                        pick = Some(Pick { word: self.word.clone(), meaning: meaning.clone(), first: false });
                    }
                    if saved && crate::word_hover::first_button(ui, priority == Some(1)).clicked() {
                        pick = Some(Pick { word: self.word.clone(), meaning: meaning.clone(), first: true });
                    }
                });
            });
            ui.label(RichText::new(meaning).size(18.).strong());
            if pos == "verb" {
                let key = crate::verbs::forms_key(&lib.lexicon, &normalize(&self.word), meaning);
                if !tables.contains(&key) {
                    crate::verbs::show(ui, &lib.lexicon, &normalize(&self.word), meaning);
                    tables.push(key);
                }
            }
            for (en, ru) in examples {
                ui.add_space(3.);
                let (job, _) = english_job(lib, en, None, 15.5, ui.visuals());
                crate::word_hover::label(ui, lib, job);
                ui.weak(ru);
            }
        }
        if !self.tenses.is_empty() {
            ui.add_space(6.);
            egui::CollapsingHeader::new(format!("In other tenses · {}", self.tenses.len()))
                .id_salt(("wordbook-tenses", &self.word))
                .show(ui, |ui| {
                    for t in &self.tenses {
                        ui.add_space(4.);
                        let label = match crate::library::kind_label(&t.kind) {
                            "" => crate::library::tense_name(&t.tense).to_owned(),
                            kind => format!("{} · {kind}", crate::library::tense_name(&t.tense)),
                        };
                        crate::tense_guide::link(ui, &t.tense, &label, 13.);
                        let (job, _) = english_job(lib, &t.en, None, 15.5, ui.visuals());
                        crate::word_hover::label(ui, lib, job);
                        ui.label(&t.ru);
                        ui.weak(&t.why);
                    }
                });
        }
        if !self.other.is_empty() {
            ui.add_space(6.);
            egui::CollapsingHeader::new("More dictionary meanings")
                .id_salt(("wordbook-other", &self.word))
                .show(ui, |ui| {
                    for (pos, meaning) in &self.other {
                        ui.horizontal_wrapped(|ui| {
                            ui.weak(pos);
                            ui.label(meaning);
                        });
                    }
                });
        }
        pick
    }
}

#[derive(Default)]
pub struct View {
    query: String,
    searched: Option<String>,
    hits: Vec<Hit>,
    selected: Option<String>,
    card: Option<Card>,
    /// The phrasal-verb list: phrase, level, meaning.
    phrasal: Vec<(String, String, String)>,
    /// Desktop only: the search field takes focus once when the page opens.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    focused: bool,
}

/// Search the dictionary tables: English by spelling, base form and prefix;
/// Russian by any form of a meaning word, then by prefix while typing.
fn search(lib: &Library, query: &str) -> Vec<Hit> {
    let q = normalize(query.trim());
    if q.is_empty() {
        return vec![];
    }
    let db = lib.dictionary_db();
    let mut scored: Vec<(u8, i64, Hit)> = Vec::new();
    if is_russian(&q) {
        let tokens: Vec<&str> = russian_words(&q).collect();
        let variant = |key: &str, out: &mut std::collections::HashSet<i64>| {
            if let Ok(mut stmt) = db.prepare_cached("SELECT variant FROM ru_search WHERE key=?")
                && let Ok(rows) = stmt.query_map([key], |r| r.get::<_, i64>(0))
            {
                out.extend(rows.flatten());
            }
        };
        let mut full: Option<std::collections::HashSet<i64>> = None;
        for token in &tokens {
            let mut set = std::collections::HashSet::new();
            for key in forms(lib, token) {
                variant(&key, &mut set);
            }
            full = Some(match full {
                None => set,
                Some(prev) => prev.intersection(&set).copied().collect(),
            });
        }
        let full = full.unwrap_or_default();
        let mut candidates = full.clone();
        // While typing: meaning words that start with the letters (кра → красный).
        if q.chars().count() >= 2 && tokens.len() == 1
            && let Ok(mut stmt) = db.prepare_cached("SELECT variant FROM ru_search WHERE key>=?1 AND key<?2 LIMIT 3000")
            && let Ok(rows) = stmt.query_map([q.clone(), format!("{q}\u{FFFF}")], |r| r.get::<_, i64>(0))
        {
            candidates.extend(rows.flatten());
        }
        let mut best: HashMap<String, (u8, i64, String)> = HashMap::new();
        let ids: Vec<i64> = candidates.into_iter().collect();
        for chunk in ids.chunks(500) {
            let list = chunk.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            let sql = format!("SELECT id,word,meaning,text,tokens,rank FROM ru_variants WHERE id IN ({list})");
            let Ok(mut stmt) = db.prepare(&sql) else { continue };
            let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)? as usize, r.get::<_, i64>(5)?))
            }) else { continue };
            for (id, word, meaning, text, count, rank) in rows.flatten() {
                let score = if text == q {
                    0
                } else if full.contains(&id) && count == tokens.len() {
                    1
                } else if full.contains(&id) {
                    2
                } else {
                    3
                };
                let entry = best.entry(word).or_insert((u8::MAX, rank, String::new()));
                if score < entry.0 {
                    *entry = (score, rank, meaning);
                }
            }
        }
        for (word, (score, rank, note)) in best {
            scored.push((score, rank, Hit { word, note }));
        }
    } else {
        let mut bases: Vec<String> = lib
            .lexicon
            .lookup(&q)
            .into_iter()
            .map(|(word, _, _)| word)
            .filter(|w| *w != q)
            .collect();
        bases.dedup();
        let mut found: HashMap<String, (u8, i64, Hit)> = HashMap::new();
        let mut add = |score: u8, rows: Vec<(String, String, i64, String)>| {
            for (key, word, rank, note) in rows {
                let entry = found.entry(key).or_insert((score, rank, Hit { word: word.clone(), note: note.clone() }));
                if score < entry.0 {
                    *entry = (score, rank, Hit { word, note });
                }
            }
        };
        let rows = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> Vec<(String, String, i64, String)> {
            db.prepare_cached(sql)
                .and_then(|mut s| {
                    s.query_map(params, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                        .map(|rows| rows.flatten().collect())
                })
                .unwrap_or_default()
        };
        const BY_KEY: &str = "SELECT key,word,rank,meaning FROM dict_words WHERE key=?";
        add(0, rows(BY_KEY, &[&q]));
        for base in &bases {
            add(1, rows(BY_KEY, &[base]));
        }
        let upper = format!("{q}\u{FFFF}");
        add(2, rows("SELECT key,word,rank,meaning FROM dict_words WHERE key>=?1 AND key<?2 ORDER BY rank LIMIT 200", &[&q, &upper]));
        // Words outside our list still open with their dictionary senses.
        for word in std::iter::once(q.clone()).chain(bases) {
            if !found.contains_key(&word) && !lib.lexicon.entries(&word).is_empty() {
                let note = lib.lexicon.entries(&word)[0].meaning.clone();
                let score = if word == q { 0 } else { 1 };
                found.insert(word.clone(), (score, i64::MAX, Hit { word, note }));
            }
        }
        scored.extend(found.into_values());
    }
    scored.sort_by(|a, b| (a.0, a.1, &a.2.word).cmp(&(b.0, b.1, &b.2.word)));
    scored.into_iter().take(MAX_HITS).map(|(_, _, hit)| hit).collect()
}

impl View {
    fn select(&mut self, lib: &Library, word: Option<String>) {
        let typed = normalize(self.query.trim());
        self.card = word.as_deref().map(|w| {
            let mut card = Card::build(lib, w);
            if !is_russian(&typed) && !typed.is_empty() && normalize(w) != typed
                && lib.lexicon.lookup(&typed).iter().any(|(base, _, _)| *base == normalize(w))
            {
                card.asked = Some(typed.clone());
            }
            // A Russian search puts the meaning it matched first.
            if is_russian(&typed)
                && let Some(hit) = self.hits.iter().find(|h| h.word == w)
                && let Some(at) = card.meanings.iter().position(|(_, m, _)| *m == hit.note)
            {
                let found = card.meanings.remove(at);
                card.meanings.insert(0, found);
            }
            card
        });
        self.selected = word;
    }

    /// Returns the sense whose star or Study first button was pressed.
    /// Show a word in the dictionary (from the phrasal-verb list).
    pub fn open(&mut self, word: &str) {
        self.query = word.to_owned();
        self.searched = None;
    }
    /// The phrasal-verb list by level: tap a phrase to open it, the star and
    /// the 1 add it to study. Returns a star/1 pick and a phrase to open.
    pub fn phrasal_page(&mut self, ui: &mut Ui, lib: &Library) -> (Option<Pick>, Option<String>) {
        if self.phrasal.is_empty() {
            self.phrasal = lib
                .dictionary_db()
                .prepare("SELECT p.phrase,p.level,d.meaning FROM phrasal_verbs p JOIN dict_words d ON d.key=p.phrase ORDER BY p.rank")
                .and_then(|mut s| {
                    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map(|rows| rows.flatten().collect())
                })
                .unwrap_or_default();
        }
        let (mut pick, mut open) = (None, None);
        ui.weak(format!(
            "{} common phrasal verbs (give up, find out, look forward to), each with examples. Tap one to see it in the dictionary.",
            self.phrasal.len()
        ));
        egui::ScrollArea::vertical().id_salt("phrasal").auto_shrink([false, false]).show(ui, |ui| {
            for level in ["a1", "a2", "b1", "b2", "c1"] {
                let items: Vec<&(String, String, String)> = self.phrasal.iter().filter(|p| p.1 == level).collect();
                if items.is_empty() {
                    continue;
                }
                egui::CollapsingHeader::new(format!("{} · {}", level.to_uppercase(), items.len()))
                    .id_salt(("phrasal-level", level))
                    .default_open(level == "a1" || level == "a2")
                    .show(ui, |ui| {
                        for (phrase, _, meaning) in items {
                            ui.horizontal(|ui| {
                                if ui.link(RichText::new(phrase).size(17.).strong()).clicked() {
                                    open = Some(phrase.clone());
                                }
                                ui.label(RichText::new(meaning).size(15.).color(ui.visuals().weak_text_color()));
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    let priority: Option<i8> = lib
                                        .db
                                        .query_row(
                                            "SELECT priority FROM cards WHERE word=? AND meaning=?",
                                            rusqlite::params![normalize(phrase), normalize(meaning)],
                                            |r| r.get(0),
                                        )
                                        .ok();
                                    let saved = priority.is_some_and(|p| p >= 0);
                                    if crate::word_hover::star_button(ui, saved).clicked() {
                                        pick = Some(Pick { word: phrase.clone(), meaning: meaning.clone(), first: false });
                                    }
                                    if saved && crate::word_hover::first_button(ui, priority == Some(1)).clicked() {
                                        pick = Some(Pick { word: phrase.clone(), meaning: meaning.clone(), first: true });
                                    }
                                });
                            });
                        }
                    });
            }
        });
        (pick, open)
    }
    /// Start without grabbing the keyboard (other pages use it).
    pub fn settle(&mut self) {
        self.focused = true;
    }
    /// Put the cursor into the search bar on the next frame (Menu → Dictionary).
    pub fn focus(&mut self) {
        self.focused = false;
    }
    /// The always-visible search bar in the top row. Returns true when the user
    /// typed, so the app shows the dictionary.
    pub fn search_bar(&mut self, ui: &mut Ui, width: f32) -> bool {
        let before = self.query.clone();
        #[cfg(target_os = "android")]
        ui.allocate_ui(egui::vec2(width, 46.), |ui| {
            crate::mobile::edit_field(ui, "Search a word · найти слово", &mut self.query, false);
        });
        #[cfg(not(target_os = "android"))]
        {
            let clear = !self.query.is_empty();
            // Right-to-left row: the Clear button sits at the right end of the field.
            if clear && ui.add_sized([58., 40.], egui::Button::new("Clear")).clicked() {
                self.query.clear();
                self.focused = false;
            }
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .id_salt("global-word-search")
                    .background_color(ui.visuals().extreme_bg_color)
                    .hint_text("Search: English or Russian word")
                    .font(egui::FontId::proportional(18.))
                    .margin(egui::Margin::symmetric(12, 9))
                    .desired_width((width - if clear { 66. } else { 0. }).max(80.)),
            );
            if !self.focused {
                edit.request_focus();
                self.focused = true;
            }
        }
        self.query != before && !self.query.trim().is_empty()
    }

    pub fn show(&mut self, ui: &mut Ui, lib: &Library) -> Option<Pick> {
        if self.searched.as_deref() != Some(self.query.as_str()) {
            self.hits = search(lib, &self.query);
            self.searched = Some(self.query.clone());
            let first = self.hits.first().map(|h| h.word.clone());
            self.select(lib, first);
        }
        ui.add_space(6.);
        if self.query.trim().is_empty() {
            let count: i64 = lib
                .dictionary_db()
                .query_row("SELECT count(*) FROM dict_words", [], |r| r.get(0))
                .unwrap_or(0);
            let count = count.to_string();
            let count = match count.len() {
                4.. => format!("{},{}", &count[..count.len() - 3], &count[count.len() - 3..]),
                _ => count,
            };
            ui.weak(format!(
                "{count} words with translations and examples. Type an English word (went, dogs) or a Russian one (собака, бежать)."
            ));
            return None;
        }
        if self.hits.is_empty() {
            ui.weak("Nothing found · Ничего не найдено");
            return None;
        }
        let mut chosen = None;
        if self.hits.len() > 1 {
            let russian = is_russian(&self.query);
            egui::ScrollArea::vertical()
                .id_salt("wordbook-hits")
                .max_height(if russian { 190. } else { 92. })
                .show(ui, |ui| {
                    if russian {
                        for hit in &self.hits {
                            let active = self.selected.as_deref() == Some(hit.word.as_str());
                            let row = ui.selectable_label(
                                active,
                                RichText::new(format!("{}  —  {}", hit.word, hit.note)).size(16.),
                            );
                            if row.clicked() {
                                chosen = Some(hit.word.clone());
                            }
                        }
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for hit in &self.hits {
                                let active = self.selected.as_deref() == Some(hit.word.as_str());
                                if ui
                                    .selectable_label(active, RichText::new(&hit.word).size(16.))
                                    .on_hover_text(&hit.note)
                                    .clicked()
                                {
                                    chosen = Some(hit.word.clone());
                                }
                            }
                        });
                    }
                });
            ui.separator();
        }
        if let Some(word) = chosen {
            self.select(lib, Some(word));
        }
        let mut pick = None;
        if let Some(card) = &self.card {
            egui::ScrollArea::vertical()
                .id_salt("wordbook-card")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    pick = card.show(ui, lib);
                });
        }
        pick
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_and_russian_queries_find_words() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("vt-wordbook-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let words = |q: &str| search(&lib, q).into_iter().map(|h| h.word).collect::<Vec<_>>();
        let know = words("know");
        assert_eq!(know.first().map(String::as_str), Some("know"));
        // An inflected form leads to its base word.
        assert!(words("knew").contains(&"know".to_owned()));
        // A Russian form finds the English word by its lemma.
        assert!(words("знаю").contains(&"know".to_owned()));
        assert!(words("знать").contains(&"know".to_owned()));
        assert!(words("").is_empty());
        let card = Card::build(&lib, "know");
        assert!(card.meanings.iter().any(|(_, _, examples)| !examples.is_empty()));
        let ctx = egui::Context::default();
        let mut view = View { query: "знать".into(), ..Default::default() };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            assert!(view.show(ui, &lib).is_none());
        });
        out.textures_delta.clear();
        assert_eq!(view.selected.as_deref(), Some("know"));
        // The star on an authored meaning adds a card with its example and removes it again.
        let (_, meaning, examples) = &card.meanings[0];
        assert!(lib.toggle_study("know", meaning)?);
        let saved = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
        assert!(examples.iter().any(|(en, _)| *en == saved.en));
        assert!(!lib.toggle_study("know", meaning)?);
        // Study first puts the sense at the front of the queue.
        lib.study_first("know", meaning)?;
        let card = lib.rows()?.into_iter().find(|e| e.word == "know").unwrap();
        assert_eq!(card.priority, 1);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}