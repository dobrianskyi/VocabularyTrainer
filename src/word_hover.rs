use crate::library::{Library, normalize};
pub use crate::wordbook::Pick;
use crate::study::{BANDS, band_badge, band_index, english_job, english_words};
use eframe::egui::{self, Align, RichText, Ui};
use std::{ops::Range, sync::Arc};

struct Definition {
    part: String,
    meaning: String,
    examples: Vec<(String, Option<String>)>,
}

struct WordCard {
    head: String,
    ipa: Option<String>,
    band: usize,
    definitions: Vec<Definition>,
    expression: Option<(String, String)>,
}

impl WordCard {
    fn lookup(lib: &Library, text: &str, word: Range<usize>) -> Self {
        let spoken = normalize(&text[word.clone()]);
        let parts = lib.lexicon.part_spans(text);
        let tag = parts.iter().find(|(r, _)| r.contains(&word.start));
        // Keep the expression preview, but resolve its first word in its own
        // context too: in “she goes home”, go is a verb, not the noun go.
        let preferred = match tag {
            Some((r, pos)) if *r == word => Some(*pos),
            Some((r, _)) if r.start == word.start => lib
                .lexicon
                .part_spans(&text[..word.end])
                .into_iter()
                .find_map(|(r, pos)| (r == word).then_some(pos)),
            _ => None,
        };
        let head = lib
            .lexicon
            .pos_lemma(&spoken, preferred)
            .or_else(|| lib.lexicon.pos_lemma(&spoken, None))
            .unwrap_or(&spoken);
        let mut senses: Vec<_> = lib.lexicon.entries(head).iter().collect();
        senses.sort_by_key(|sense| Some(sense.pos.as_str()) != preferred);
        let dictionary_ipa = senses
            .first()
            .map(|s| s.ipa.clone())
            .filter(|s| !s.is_empty());
        let ipa = if spoken == head { dictionary_ipa.clone() } else { None }
            .or_else(|| lib.ipa.get(&spoken))
            .or(dictionary_ipa)
            .map(|ipa| lib.reading(&spoken, &ipa))
            .map(|(ipa, russian)| match russian {
                Some(russian) => format!("{ipa} · {russian}"),
                None => ipa,
            });
        let mut definitions: Vec<Definition> = senses
            .into_iter()
            .map(|sense| {
                // Only authored bilingual pairs: dictionary senses carry no example.
                let examples: Vec<_> = lib
                    .curated_for_part(head, &sense.meaning, Some(&sense.pos))
                    .into_iter().flatten()
                    .take(2)
                    .map(|(en, ru)| (en.to_owned(), Some(ru.to_owned())))
                    .collect();
                Definition {
                    part: sense.pos.clone(),
                    meaning: sense.meaning.clone(),
                    examples,
                }
            })
            .collect();
        // User-authored entries are part of the dictionary immediately, including words
        // absent from the embedded lexicon.
        if let Ok(mut stmt) = lib.db.prepare("SELECT meaning,pos,en,ru FROM dictionary_entries WHERE word=? OR word=? ORDER BY rowid")
            && let Ok(rows) = stmt.query_map(rusqlite::params![head,spoken],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))) {
                for (meaning,part,en,ru) in rows.flatten() {
                    if !definitions.iter().any(|d|d.meaning==meaning && d.part==part) {
                        definitions.push(Definition {part,meaning, examples: if en.is_empty(){vec![]}else{vec![(en,(!ru.is_empty()).then_some(ru))]} });
                    }
                }
            }

        let expression = tag
            .filter(|(r, _)| text[r.clone()].contains(' '))
            .and_then(|(r, _)| {
                let phrase = normalize(&text[r.clone()]);
                let (first, tail) = phrase.split_once(' ')?;
                let lemma = lib.lexicon.pos_lemma(&phrase, None).or_else(|| {
                    let verb = lib.lexicon.pos_lemma(first, Some("verb"))?;
                    lib.lexicon
                        .pos_lemma(&format!("{verb} {tail}"), Some("verb"))
                })?;
                Some((
                    lemma.to_owned(),
                    lib.lexicon.entries(lemma).first()?.meaning.clone(),
                ))
            });
        Self {
            head: head.to_owned(),
            ipa,
            band: band_index(lib.displayed_rank(&spoken)),
            definitions,
            expression,
        }
    }

    // With actions, every meaning gets a star that adds that sense to
    // study or, pressed again, takes it out, and example sentences stay clickable for drilling deeper.
    // The hover preview passes false and stays a read-only glance.
    fn show(
        &self,
        ui: &mut Ui,
        lib: &Library,
        spoken: &str,
        actions: bool,
    ) -> Option<Pick> {
        let mut pick = None;
        // The star adds or removes the sense; once added, Study first moves it
        // to the front of the new-card queue.
        let mut star = |ui: &mut Ui, word: &str, meaning: &str| {
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let priority: Option<i8> = lib
                    .db
                    .query_row(
                        "SELECT priority FROM cards WHERE word=? AND meaning=?",
                        rusqlite::params![normalize(word), normalize(meaning)],
                        |r| r.get(0),
                    )
                    .ok();
                let saved = priority.is_some_and(|p| p >= 0);
                if star_button(ui, saved).clicked() {
                    pick = Some(Pick { word: word.to_owned(), meaning: meaning.to_owned(), first: false });
                }
                if saved && first_button(ui, priority == Some(1)).clicked() {
                    pick = Some(Pick { word: word.to_owned(), meaning: meaning.to_owned(), first: true });
                }
            });
        };
        let example = |ui: &mut Ui, en: &str| {
            if actions {
                let (job, _) = english_job(lib, en, None, 15., ui.visuals());
                label(ui, lib, job);
            } else {
                ui.label(RichText::new(en).italics());
            }
        };
        let (band, color) = BANDS[self.band];
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(spoken).size(21.).strong());
            if normalize(spoken) != self.head {
                ui.weak(format!("({})", self.head));
            }
            ui.with_layout(
                egui::Layout::right_to_left(Align::Center).with_main_wrap(true),
                |ui| {
                    band_badge(ui, band, color);
                    if let Some(ipa) = &self.ipa {
                        let (ipa, russian) = match ipa.split_once(" · ") {
                            Some((ipa, russian)) => (ipa, Some(russian)),
                            None => (ipa.as_str(), None),
                        };
                        crate::study::pronunciation(ui, ipa, russian, 16.);
                    }
                },
            );
        });
        egui::ScrollArea::vertical()
            .max_height(ui.ctx().content_rect().height() * 0.42)
            .show(ui, |ui| {
                if self.definitions.is_empty() {
                    ui.weak("No local dictionary entry");
                }
                for item in &self.definitions {
                    ui.separator();
                    ui.horizontal(|ui| {
                        let pos = match item.part.as_str() {
                            "phraseologicalUnit" => "expression",
                            pos => pos,
                        };
                        crate::study::part_label(
                            ui,
                            pos,
                            crate::study::part_color(pos).unwrap_or(ui.visuals().text_color()),
                        );
                        if actions {
                            star(ui, &self.head, &item.meaning);
                        }
                    });
                    ui.label(RichText::new(&item.meaning).size(15.));
                    if item.part == "verb" {
                        crate::verbs::show(ui, &lib.lexicon, &self.head, &item.meaning);
                    }
                    for (en, ru) in &item.examples {
                        ui.add_space(2.);
                        example(ui, en);
                        if let Some(ru) = ru {
                            ui.weak(ru);
                        }
                    }
                }
                if let Some((phrase, meaning)) = &self.expression {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(phrase).strong());
                        if actions {
                            star(ui, phrase, meaning);
                        }
                    });
                    ui.label(meaning);
                }
            });
        pick
    }
}

/// A small gold star drawn with the painter, so it never depends on a font
/// glyph. Filled when the sense is already in study, outline otherwise.
pub(crate) fn star_button(ui: &mut Ui, saved: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(30., 30.), egui::Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 8., ui.visuals().widgets.hovered.bg_fill);
    }
    let center = rect.center();
    let mut points = Vec::with_capacity(10);
    for i in 0..10 {
        let radius = if i % 2 == 0 { 10. } else { 4.4 };
        let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.;
        points.push(center + egui::vec2(angle.cos() * radius, angle.sin() * radius));
    }
    let gold = egui::Color32::from_rgb(232, 185, 62);
    let painter = ui.painter();
    if saved {
        // A star is concave, so fill it as a fan of convex triangles.
        for i in 0..10 {
            painter.add(egui::Shape::convex_polygon(
                vec![center, points[i], points[(i + 1) % 10]],
                gold,
                egui::Stroke::NONE,
            ));
        }
        painter.add(egui::Shape::closed_line(
            points,
            egui::Stroke::new(1.5, egui::Color32::from_rgb(146, 110, 20)),
        ));
    } else {
        painter.add(egui::Shape::closed_line(
            points,
            egui::Stroke::new(1.8, gold),
        ));
    }
    response.on_hover_text(if saved { "Remove from study" } else { "Add to study" })
}

/// The "study first" icon beside the star: a circle with 1, drawn with the
/// painter. Filled when the sense is first in the new-card queue.
pub(crate) fn first_button(ui: &mut Ui, first: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(30., 30.), egui::Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(rect, 8., ui.visuals().widgets.hovered.bg_fill);
    }
    let center = rect.center();
    // The star's gold, so the two icons read as one control.
    let accent = egui::Color32::from_rgb(232, 185, 62);
    let painter = ui.painter();
    if first {
        painter.circle_filled(center, 10., accent);
        painter.circle_stroke(center, 10., egui::Stroke::new(1.5, egui::Color32::from_rgb(146, 110, 20)));
    } else {
        painter.circle_stroke(center, 9.5, egui::Stroke::new(1.8, accent));
    }
    painter.text(
        center + egui::vec2(0., 0.5),
        egui::Align2::CENTER_CENTER,
        "1",
        egui::FontId::proportional(14.),
        if first { egui::Color32::from_gray(20) } else { accent },
    );
    response.on_hover_text(if first {
        "First in the new-card queue — tap to return it to the normal queue"
    } else {
        "Study first — put it at the front of the new-card queue"
    })
}

// The label paints this very galley, so word rectangles follow wrapping, font
// metrics and alignment. A word split between rows gets a hit area on each row.
pub fn label(ui: &mut Ui, lib: &Library, mut job: egui::text::LayoutJob) {
    job.wrap.max_width = ui.available_width();
    job.halign = ui.layout().horizontal_placement();
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let response =
        ui.add(egui::Label::new(galley.clone()).selectable(!cfg!(target_os = "android")));
    if !ui.is_rect_visible(response.rect) {
        return;
    }
    let origin = egui::pos2(
        galley
            .job
            .halign
            .align_size_within_range(0., response.rect.x_range())
            .min,
        response.rect.top(),
    );
    let text = galley.text();
    let mut chars = text.char_indices().peekable();
    let mut words = english_words(text).peekable();
    for (row_index, row) in galley.rows.iter().enumerate() {
        let mut glyphs = row.glyphs.iter();
        while let Some(glyph) = glyphs.next() {
            let Some((byte, _)) = chars.next() else { break };
            while words.peek().is_some_and(|w| w.end <= byte) {
                words.next();
            }
            let Some(word) = words.peek() else {
                return;
            };
            if !word.contains(&byte) {
                continue;
            }
            let mut right = glyph.max_x();
            while !glyphs.as_slice().is_empty() && chars.peek().is_some_and(|(b, _)| *b < word.end)
            {
                right = glyphs.next().unwrap().max_x();
                chars.next();
            }
            let left_top = origin + row.pos.to_vec2() + egui::vec2(glyph.pos.x, 0.);
            let bounds =
                egui::Rect::from_min_size(left_top, egui::vec2(right - glyph.pos.x, row.size.y));
            let id = response.id.with((row_index, word.start));
            #[cfg(target_os = "android")]
            if ui.interact(bounds, id, egui::Sense::click()).clicked() {
                let card = Arc::new(WordCard::lookup(lib, text, word.clone()));
                let spoken = text[word.clone()].to_owned();
                ui.data_mut(|d| d.insert_temp(tapped_id(), (spoken, card)));
            }
            #[cfg(not(target_os = "android"))]
            if ui
                .interact(bounds, id.with("pin"), egui::Sense::click())
                .clicked()
            {
                let card = Arc::new(WordCard::lookup(lib, text, word.clone()));
                let spoken = text[word.clone()].to_owned();
                ui.data_mut(|d| d.insert_temp(pinned_id(), (spoken, card)));
            }
            #[cfg(not(target_os = "android"))]
            let hit = ui.interact(bounds, id, egui::Sense::hover());
            #[cfg(not(target_os = "android"))]
            hit.on_hover_ui(|ui| {
                let width = 360_f32.min(ui.ctx().content_rect().width() - 32.);
                ui.set_width(width);
                let slot = egui::Id::unique("dictionary-hover-last");
                let key = id.with((text, word.end));
                let cached = ui.data(|d| d.get_temp::<(egui::Id, Arc<WordCard>)>(slot));
                let card = match cached {
                    Some((old, card)) if old == key => card,
                    _ => {
                        let card = Arc::new(WordCard::lookup(lib, text, word.clone()));
                        ui.data_mut(|d| d.insert_temp(slot, (key, card.clone())));
                        card
                    }
                };
                card.show(ui, lib, &text[word.clone()], false);
            });
        }
        if row.ends_with_newline {
            chars.next();
        }
    }
}

#[cfg(not(target_os = "android"))]
fn pinned_id() -> egui::Id {
    egui::Id::unique("pinned-word")
}

// Desktop click pins the card into a modal dialog, where the stars work.
// A word tapped inside the modal replaces the card, so examples drill down.
#[cfg(not(target_os = "android"))]
pub fn show_pinned(ctx: &egui::Context, lib: &Library) -> Option<Pick> {
    type Pinned = (String, Arc<WordCard>);
    let (spoken, card) = ctx.data(|d| d.get_temp::<Pinned>(pinned_id()))?;
    let dialog = egui::Modal::new(egui::Id::unique("pinned-dictionary")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 64.).clamp(120., 400.));
        let pick = card.show(ui, lib, &spoken, true);
        ui.add_space(8.);
        let close = ui
            .add_sized([ui.available_width(), 44.], egui::Button::new("Close"))
            .clicked();
        (close, pick)
    });
    let should_close = dialog.should_close();
    let (close, pick) = dialog.inner;
    if pick.is_none() && (close || should_close) {
        ctx.data_mut(|d| d.remove::<Pinned>(pinned_id()));
    }
    pick
}

#[cfg(target_os = "android")]
fn tapped_id() -> egui::Id {
    egui::Id::unique("tapped-word")
}

#[cfg(target_os = "android")]
pub fn show_tapped(ctx: &egui::Context, lib: &Library) -> Option<Pick> {
    type Tapped = (String, Arc<WordCard>);
    let (spoken, card) = ctx.data(|d| d.get_temp::<Tapped>(tapped_id()))?;
    let dialog = egui::Modal::new(egui::Id::unique("touch-dictionary")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 64.).clamp(120., 380.));
        let pick = card.show(ui, lib, &spoken, true);
        ui.add_space(8.);
        let close = ui
            .add_sized([ui.available_width(), 44.], egui::Button::new("Close"))
            .clicked();
        (close, pick)
    });
    let should_close = dialog.should_close();
    let (close, pick) = dialog.inner;
    if pick.is_none() && (close || should_close) {
        ctx.data_mut(|d| d.remove::<Tapped>(tapped_id()));
    }
    pick
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_with_actions_renders_without_panic() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("vt-card-actions-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let text = "I tried to avoid him.";
        let start = text.find("avoid").unwrap();
        let card = WordCard::lookup(&lib, text, start..start + 5);
        assert!(!card.definitions.is_empty());
        let ctx = egui::Context::default();
        for actions in [false, true] {
            let mut pick = Some(Pick { word: "sentinel".into(), meaning: "sentinel".into(), first: false });
            let mut out = ctx.run_ui(Default::default(), |ui| {
                pick = card.show(ui, &lib, "avoid", actions);
            });
            out.textures_delta.clear();
            // Nothing is clicked in a headless pass, so no sense is picked.
            assert!(pick.is_none());
        }
        // A pinned card opens the desktop modal with the same actions UI.
        ctx.data_mut(|d| d.insert_temp(pinned_id(), ("avoid".to_owned(), Arc::new(card))));
        let mut modal_pick = Some(Pick { word: "sentinel".into(), meaning: "sentinel".into(), first: false });
        let mut out = ctx.run_ui(Default::default(), |ui| {
            modal_pick = show_pinned(ui.ctx(), &lib);
        });
        out.textures_delta.clear();
        assert!(modal_pick.is_none());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn inflections_resolve_in_search_highlighting_and_word_cards() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("vt-forms-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for (text, form, base, part) in [
            ("She goes home.", "goes", "go", "verb"),
            ("She sleeps well.", "sleeps", "sleep", "verb"),
            ("She is sleeping.", "sleeping", "sleep", "verb"),
            ("He studies English.", "studies", "study", "verb"),
            ("The dog runs.", "runs", "run", "verb"),
            ("She leaves early.", "leaves", "leave", "verb"),
            ("The leaves fell.", "leaves", "leaf", "noun"),
            ("She lives here.", "lives", "live", "verb"),
            ("Many lives changed.", "lives", "life", "noun"),
            ("I saw it.", "saw", "see", "verb"),
            ("A saw.", "saw", "saw", "noun"),
            ("She stopped.", "stopped", "stop", "verb"),
            ("He tried.", "tried", "try", "verb"),
            ("She is making tea.", "making", "make", "verb"),
            ("She went home.", "went", "go", "verb"),
            ("Two books.", "books", "book", "noun"),
            ("The boxes.", "boxes", "box", "noun"),
            ("The babies.", "babies", "baby", "noun"),
            ("The children.", "children", "child", "noun"),
            ("The mice.", "mice", "mouse", "noun"),
            ("The cats sleep.", "sleep", "sleep", "verb"),
            ("The cats sleep.", "cats", "cat", "noun"),
            ("The watches.", "watches", "watch", "noun"),
            ("She watches TV.", "watches", "watch", "verb"),
            ("He ran.", "ran", "run", "verb"),
            ("She is running.", "running", "run", "verb"),
            ("The news.", "news", "news", "noun"),
        ] {
            let start = text.find(form).unwrap();
            let range = start..start + form.len();
            assert_eq!(
                lib.lexicon.span(text, base, false),
                Some(range.clone()),
                "{text}"
            );
            assert!(
                lib.lexicon
                    .lookup(form)
                    .iter()
                    .any(|(w, _, p)| w == base && p == part),
                "{text}"
            );
            let card = WordCard::lookup(&lib, text, range);
            assert_eq!(card.head, base, "{text}");
            assert_eq!(card.definitions[0].part, part, "{text}");
        }
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn hover_uses_context_and_spoken_form_without_creating_cards() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("vt-hover-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let text = "I tried.\nGive it a try.";
        let past = WordCard::lookup(&lib, text, 2..7);
        assert_eq!(past.head, "try");
        assert_eq!(past.definitions[0].part, "verb");
        // IPA with the Russian-letter reading of the same IPA.
        assert_eq!(past.ipa, lib.ipa.get("tried"));
        assert!(lib.ipa.get("tried").unwrap().contains(" · "));
        assert!(
            past.definitions[0]
                .examples
                .iter()
                .any(|(_, ru)| ru.is_some())
        );
        let start = text.rfind("try").unwrap();
        let noun = WordCard::lookup(&lib, text, start..start + 3);
        assert_eq!(noun.definitions[0].part, "noun");
        let text = "I’m going to sell my bike.";
        let start = text.find("going").unwrap();
        let going = WordCard::lookup(&lib, text, start..start + 5);
        assert_eq!(going.expression.unwrap().0, "going to");
        let missing = WordCard::lookup(&lib, "xyzzzy", 0..6);
        assert!(missing.definitions.is_empty());
        assert!(lib.rows()?.is_empty());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
