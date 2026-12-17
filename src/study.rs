use crate::library::{Entry, Library};
use eframe::egui::{self, Color32, FontFamily, FontId, RichText, Ui};
use std::ops::Range;

pub fn fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Interface".into(),
        egui::FontData::from_static(include_bytes!("../assets/interface.ttf")).into(),
    );
    fonts
        .families
        .get_mut(&FontFamily::Proportional)
        .unwrap()
        .insert(0, "Interface".into());
    fonts.font_data.insert(
        "phonetics".into(),
        egui::FontData::from_static(include_bytes!("../assets/study-phonetics.ttf")).into(),
    );
    fonts
        .families
        .insert(FontFamily::Name("IPA".into()), vec!["phonetics".into()]);
    ctx.set_fonts(fonts);
}
/// Bands of the word list: the Oxford levels A1–C1, then C2 and rarer words in
/// 13 equal parts of about 1,000, then words outside the list.
pub const LEVEL_BANDS: usize = 5;
pub const C2_PARTS: usize = 13;
pub const BAND_COUNT: usize = LEVEL_BANDS + C2_PARTS;
pub const BANDS: [(&str, Color32); BAND_COUNT + 1] = [
    ("A1", Color32::from_rgb(116, 239, 145)),
    ("A2", Color32::from_rgb(100, 218, 255)),
    ("B1", Color32::from_rgb(255, 223, 107)),
    ("B2", Color32::from_rgb(255, 163, 103)),
    ("C1", Color32::from_rgb(211, 160, 255)),
    ("C2 · 1", Color32::from_rgb(255, 146, 180)),
    ("C2 · 2", Color32::from_rgb(116, 239, 145)),
    ("C2 · 3", Color32::from_rgb(100, 218, 255)),
    ("C2 · 4", Color32::from_rgb(255, 223, 107)),
    ("C2 · 5", Color32::from_rgb(255, 163, 103)),
    ("C2 · 6", Color32::from_rgb(211, 160, 255)),
    ("C2 · 7", Color32::from_rgb(255, 146, 180)),
    ("C2 · 8", Color32::from_rgb(116, 239, 145)),
    ("C2 · 9", Color32::from_rgb(100, 218, 255)),
    ("C2 · 10", Color32::from_rgb(255, 223, 107)),
    ("C2 · 11", Color32::from_rgb(255, 163, 103)),
    ("C2 · 12", Color32::from_rgb(211, 160, 255)),
    ("C2 · 13", Color32::from_rgb(255, 146, 180)),
    ("Outside the list", Color32::from_rgb(255, 146, 180)),
];

/// List positions (0-based, end exclusive) where each band starts, plus the end.
fn band_starts() -> &'static [usize; BAND_COUNT + 1] {
    static STARTS: std::sync::OnceLock<[usize; BAND_COUNT + 1]> = std::sync::OnceLock::new();
    STARTS.get_or_init(|| {
        let levels: Vec<&str> = crate::dictionary::text("frequency_levels").lines().collect();
        let mut starts = [levels.len(); BAND_COUNT + 1];
        for (band, level) in ["a1", "a2", "b1", "b2", "c1"].iter().enumerate() {
            starts[band] = levels.iter().position(|l| l == level).unwrap_or(levels.len());
        }
        let c2 = levels.iter().position(|l| *l == "c2").unwrap_or(levels.len());
        for part in 0..=C2_PARTS {
            starts[LEVEL_BANDS + part] = c2 + (levels.len() - c2) * part / C2_PARTS;
        }
        starts
    })
}
/// The list positions of a band (0-based, end exclusive).
pub fn band_range(band: usize) -> std::ops::Range<usize> {
    let starts = band_starts();
    if band >= BAND_COUNT {
        return starts[BAND_COUNT]..starts[BAND_COUNT];
    }
    starts[band]..starts[band + 1]
}
pub fn band_index(rank: Option<u32>) -> usize {
    let starts = band_starts();
    rank.map(|r| r as usize)
        .filter(|r| (1..=starts[BAND_COUNT]).contains(r))
        .map_or(BAND_COUNT, |r| starts[1..].iter().position(|&end| r <= end).unwrap_or(BAND_COUNT))
}
pub fn part_color(pos: &str) -> Option<Color32> {
    match pos {
        "noun" | "proper noun" => Some(Color32::from_rgb(64, 239, 118)),
        "verb" => Some(Color32::from_rgb(255, 80, 83)),
        "adjective" => Some(Color32::GOLD),
        "expression" | "phraseologicalUnit" | "proverb" => Some(Color32::from_rgb(216, 151, 255)),
        "pronoun" => Some(Color32::from_rgb(156, 211, 206)),
        "conjunction" => Some(Color32::from_rgb(201, 195, 173)),
        "article" | "determiner" => Some(Color32::from_rgb(194, 196, 185)),
        "adverb" => Some(Color32::from_rgb(239, 178, 128)),
        "interjection" => Some(Color32::from_rgb(234, 173, 205)),
        "preposition" | "postposition" => Some(Color32::from_rgb(155, 188, 242)),
        "numeral" => Some(Color32::from_rgb(222, 192, 152)),
        "particle" => Some(Color32::from_rgb(173, 187, 197)),
        _ => None,
    }
}
fn readable(color: Color32, dark: bool) -> Color32 {
    if dark {
        color
    } else {
        Color32::from_rgb(color.r() / 2, color.g() / 2, color.b() / 2)
    }
}

pub(crate) fn english_words(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let (start, _) = chars.find(|(_, c)| c.is_alphabetic())?;
        while let Some(&(_, c)) = chars.peek() {
            let apostrophe = matches!(c, '\'' | '’')
                && chars
                    .clone()
                    .nth(1)
                    .is_some_and(|(_, next)| next.is_alphabetic());
            if !c.is_alphabetic() && !apostrophe {
                break;
            }
            chars.next();
        }
        Some(start..chars.peek().map_or(text.len(), |(at, _)| *at))
    })
}

pub fn english_job<'a>(
    lib: &'a Library,
    text: &str,
    target: Option<Range<usize>>,
    size: f32,
    visuals: &egui::Visuals,
) -> (egui::text::LayoutJob, Vec<(&'a str, Color32)>) {
    let mut job = egui::text::LayoutJob::default();
    let base = egui::TextFormat::simple(FontId::proportional(size), visuals.strong_text_color());
    let mut parts = lib.lexicon.part_spans(text).into_iter().peekable();
    let mut key = Vec::new();
    let mut end = 0;
    for word in english_words(text) {
        job.append(&text[end..word.start], 0., base.clone());
        let rank = lib.displayed_rank(&text[word.clone()]);
        let mut word_style = base.clone();
        word_style.color = readable(BANDS[band_index(rank)].1, visuals.dark_mode);
        word_style.italics = target.as_ref().is_some_and(|r| r.contains(&word.start));
        let mut start = word.start;
        while start < word.end {
            while parts.peek().is_some_and(|(r, _)| r.end <= start) {
                parts.next();
            }
            let mut style = word_style.clone();
            let mut stop = word.end;
            if let Some((r, pos)) = parts.peek() {
                if r.contains(&start) {
                    stop = stop.min(r.end);
                    if let Some(color) = part_color(pos) {
                        let ink = readable(color, visuals.dark_mode);
                        style.underline = egui::Stroke::new(1.5, ink);
                        if !key.contains(&(*pos, ink)) {
                            key.push((*pos, ink));
                        }
                    }
                } else {
                    stop = stop.min(r.start);
                }
            }
            job.append(&text[start..stop], 0., style);
            start = stop;
        }
        end = word.end;
    }
    job.append(&text[end..], 0., base);
    (job, key)
}

pub fn english(
    ui: &mut Ui,
    lib: &Library,
    text: &str,
    size: f32,
    target: Option<Range<usize>>,
    legend: bool,
) {
    let (job, key) = english_job(lib, text, target, size, ui.visuals());
    crate::word_hover::label(ui, lib, job);
    if legend && !key.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for (label, ink) in key {
                part_label(ui, label, ink);
            }
        });
    }
}

pub fn reverse_prompt(
    ui: &mut Ui,
    lib: &Library,
    text: &str,
    size: f32,
    target: Option<Range<usize>>,
    revealed: bool,
) {
    let (job, _) = english_job(lib, text, target, size, ui.visuals());
    if revealed {
        crate::word_hover::label(ui, lib, job);
    } else {
        ui.add(egui::Label::new(job).wrap());
    }
}

pub fn part_label(ui: &mut Ui, label: &str, ink: Color32) {
    let mut job = egui::text::LayoutJob::default();
    let mut format = egui::TextFormat::simple(FontId::proportional(13.), ui.visuals().text_color());
    format.underline = egui::Stroke::new(1.5, ink);
    job.append(label, 0., format);
    ui.label(job);
}

fn russian(ui: &mut Ui, text: &str, span: Option<Range<usize>>, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::default();
    let normal =
        egui::TextFormat::simple(FontId::proportional(size), ui.visuals().strong_text_color());
    let span = span.unwrap_or(0..0);
    job.append(&text[..span.start], 0., normal.clone());
    let mut focus = normal.clone();
    focus.color = readable(color, ui.visuals().dark_mode);
    job.append(&text[span.clone()], 0., focus);
    job.append(&text[span.end..], 0., normal);
    ui.add(egui::Label::new(job).wrap());
}
fn section(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui)) {
    ui.add_space(9.);
    ui.separator();
    ui.add_space(7.);
    ui.label(RichText::new(title).size(14.));
    ui.add_space(3.);
    body(ui);
}
pub(crate) fn band_badge(ui: &mut Ui, band: &str, color: Color32) {
    let ink = Color32::from_gray(24);
    let text = ui
        .painter()
        .layout_no_wrap(band.to_owned(), FontId::proportional(11.5), ink);
    let size = text.size() + egui::vec2(10., 4.);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 3., color);
    ui.painter()
        .galley(rect.min + egui::vec2(5., 2.), text, ink);
}
pub fn card(
    ui: &mut Ui,
    lib: &Library,
    e: &Entry,
    revealed: bool,
    hint: bool,
    reverse: bool,
    swap: Option<&mut i8>,
) {
    let color = BANDS[band_index(e.rank)].1;
    // A tense example carries its own meaning form (приготовил for готовить) and a note.
    let tense = lib.tense_note(&e.word, &e.en);
    let dark = ui.visuals().dark_mode;
    let face = egui::Frame::new().corner_radius(12.).inner_margin(18);
    let prompt_fill = if dark {
        Color32::from_gray(48)
    } else {
        Color32::from_gray(232)
    };
    face.fill(prompt_fill).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let title = if reverse {
                "Translate into Russian"
            } else {
                "Translate into English"
            };
            ui.label(RichText::new(title).size(16.).strong());
        });
        ui.add_space(6.);
        if e.ru.is_empty() {
            ui.label("No practice sentence yet.");
            ui.label(&e.meaning);
            return;
        }
        if !e.word.is_empty()
            && !e.meaning.is_empty()
            && crate::library::normalize(&e.en) == crate::library::normalize(&e.word)
            && crate::library::normalize(&e.ru) == crate::library::normalize(&e.meaning)
        {
            ui.weak("Для этого значения пока нет примера.");
        }
        let ru_meaning = tense.as_ref().map_or(&e.meaning, |t| &t.meaning);
        let (prompt, target) = if reverse {
            (&e.en, &e.word)
        } else {
            (&e.ru, ru_meaning)
        };
        let span = lib.lexicon.span(prompt, target, !reverse);
        let fallback = span.is_none();
        if reverse {
            reverse_prompt(ui, lib, prompt, 27., span, revealed);
        } else {
            russian(ui, prompt, span, 27., color);
        }
        if fallback {
            ui.label(RichText::new(format!("Focus on “{target}”")).color(color));
        }
        // Russian to English: name the synonyms that are not the answer.
        if !reverse {
            let others = lib.synonyms(&e.word, &e.meaning);
            if !others.is_empty() {
                ui.label(
                    RichText::new(format!("Another word, not: {}", others.join(", ")))
                        .size(14.)
                        .color(ui.visuals().weak_text_color()),
                );
            }
        }
        if hint && !revealed {
            ui.weak(format!(
                "First letter: {}…",
                (if reverse { &e.meaning } else { &e.word })
                    .chars()
                    .next()
                    .unwrap_or('?')
            ));
        }
    });
    if !revealed {
        return;
    }
    ui.add_space(18.);
    let answer_fill = if dark {
        Color32::from_gray(33)
    } else {
        Color32::from_rgb(249, 248, 246)
    };
    face.fill(answer_fill)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Answer").size(16.).strong());
            ui.add_space(6.);
            // The answer sentence with the arrows that switch to another example.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                if let Some(swap) = swap {
                    for (direction, tooltip) in [(1, "Next example"), (-1, "Previous example")] {
                        let response = ui
                            .add_sized([32., 32.], egui::Button::new(""))
                            .on_hover_text(tooltip);
                        let center = response.rect.center();
                        let dx = direction as f32;
                        let stroke = egui::Stroke::new(1.8, ui.style().interact(&response).fg_stroke.color);
                        ui.painter().line_segment(
                            [center - egui::vec2(7., 0.), center + egui::vec2(7., 0.)],
                            stroke,
                        );
                        ui.painter().line(
                            vec![
                                center + egui::vec2(dx * 2., -5.),
                                center + egui::vec2(dx * 7., 0.),
                                center + egui::vec2(dx * 2., 5.),
                            ],
                            stroke,
                        );
                        if response.clicked() {
                            *swap = direction;
                        }
                    }
                }
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    if reverse {
                        russian(
                            ui,
                            &e.ru,
                            lib.lexicon.span(&e.ru, tense.as_ref().map_or(&e.meaning, |t| &t.meaning), true),
                            25.,
                            color,
                        );
                    } else if !e.en.is_empty() {
                        english(
                            ui,
                            lib,
                            &e.en,
                            25.,
                            lib.lexicon.span(&e.en, &e.word, false),
                            false,
                        );
                    }
                });
            });
            if let Some(t) = &tense {
                ui.add_space(4.);
                let label = match crate::library::kind_label(&t.kind) {
                    "" => crate::library::tense_name(&t.tense).to_owned(),
                    kind => format!("{} · {kind}", crate::library::tense_name(&t.tense)),
                };
                crate::tense_guide::link(ui, &t.tense, &label, 14.);
                ui.label(RichText::new(&t.why).size(14.).color(ui.visuals().weak_text_color()));
            }
            section(ui, "Dictionary", |ui| {
                let heading = |ui: &mut Ui| {
                    let headword = egui::text::LayoutJob::simple_singleline(
                        e.word.clone(),
                        FontId::proportional(34.),
                        color,
                    );
                    crate::word_hover::label(ui, lib, headword);
                };
                // Pronunciation and the level badge on the headword's line.
                let details = |ui: &mut Ui| {
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true),
                        |ui| {
                            let (level, level_color) = BANDS[band_index(e.rank)];
                            band_badge(ui, level, level_color);
                            if let Some(ipa) = Some(e.pronunciation.clone())
                                .filter(|s| !s.is_empty())
                                .or_else(|| lib.ipa.get(&e.word))
                            {
                                let (ipa, russian) = lib.reading(&e.word, &ipa);
                                pronunciation(ui, &ipa, russian.as_deref(), 22.);
                            }
                        },
                    );
                };
                ui.horizontal_wrapped(|ui| {
                    heading(ui);
                    details(ui);
                });
                if !e.pos.is_empty() {
                    ui.small(match e.pos.as_str() {
                        "phraseologicalUnit" => "expression",
                        other => other,
                    });
                }
                ui.label(RichText::new(&e.meaning).size(18.));
                if e.pos == "verb" {
                    crate::verbs::show(ui, &lib.lexicon, &e.word, &e.meaning);
                }
                if let Some((en, ru)) = &e.dictionary_example {
                    ui.add_space(6.);
                    english(
                        ui,
                        lib,
                        en,
                        19.,
                        lib.lexicon.span(en, &e.word, false),
                        false,
                    );
                    ui.label(RichText::new(ru).size(16.));
                }
            });
            if let Err(error) = crate::problem::revealed(ui, &lib.db, &e.id) {
                ui.weak(error.to_string());
            }
            if e.examples.iter().any(|(en, _, _)| en != &e.en) {
                section(ui, "Examples", |ui| {
                    for (en, ru, _) in &e.examples {
                        if en == &e.en {
                            continue;
                        }
                        english(
                            ui,
                            lib,
                            en,
                            19.,
                            lib.lexicon.span(en, &e.word, false),
                            false,
                        );
                        ui.label(RichText::new(ru).size(16.));
                        ui.add_space(6.);
                    }
                });
            }
            if !e.context.is_empty() {
                section(ui, "From your video", |ui| {
                    for (en, ru) in std::iter::once((&e.context, &e.context_ru))
                        .chain(e.other_contexts.iter().map(|(en, ru)| (en, ru)))
                    {
                        english(
                            ui,
                            lib,
                            en,
                            19.,
                            lib.lexicon.span(en, &e.word, false),
                            false,
                        );
                        ui.add_space(4.);
                        ui.add(
                            egui::Label::new(
                                RichText::new(if ru.is_empty() {
                                    "Translation unavailable"
                                } else {
                                    ru
                                })
                                .size(17.),
                            )
                            .wrap(),
                        );
                        ui.add_space(4.);
                    }
                });
            }
        });
}

pub fn statistics(ui: &mut Ui, lib: &Library, e: &Entry) {
    use chrono::{DateTime, Local};
    let local = |time| {
        DateTime::from_timestamp(time, 0)
            .map(|d| d.with_timezone(&Local).format("%d %b %Y %H:%M").to_string())
            .unwrap_or_default()
    };
    ui.add_space(6.);
    let next = if e.priority < 0 {
        "Paused".to_owned()
    } else if e.reviews == 0 {
        "Not studied yet".to_owned()
    } else {
        local(e.due)
    };
    egui::CollapsingHeader::new("Card information").show(ui, |ui| {
        crate::design::stats_table(
            ui,
            "card-statistics",
            &[("Ratings", e.reviews.to_string()), ("Next review", next)],
        );
        if let Err(error) = crate::statistics::card_info(ui, lib, e) {
            ui.weak(error.to_string());
        }
    });
}

/// IPA in the phonetic font, followed by the Russian-letter reading when
/// there is one, on one right-aligned line: /həˈləʊ/ · хэло́у. Inside a
/// right-to-left row the labels join that row.
pub fn pronunciation(ui: &mut Ui, ipa: &str, russian: Option<&str>, size: f32) {
    let draw = |ui: &mut Ui| {
        if let Some(russian) = russian {
            ui.label(
                RichText::new(russian)
                    .size(size * 0.8)
                    .color(ui.visuals().weak_text_color()),
            )
            .on_hover_text("Russian-letter reading");
            ui.weak("·");
        }
        ui.label(
            RichText::new(ipa)
                .font(FontId::new(size, FontFamily::Name("IPA".into())))
                .color(ui.visuals().strong_text_color()),
        );
    };
    if ui.layout().main_dir() == egui::Direction::RightToLeft {
        draw(ui);
    } else {
        // One line high, so a top-down parent does not centre it in all its free space.
        let line = egui::vec2(ui.available_width(), size * 1.5);
        ui.allocate_ui_with_layout(
            line,
            egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true),
            draw,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequency_ink_is_independent_of_grammar_lines() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("vt-word-colours-{}", std::process::id()));
        let lib = Library::open(&root)?;
        let text = "I’m going to sell my bike. I try to avoid him… xyzzzy!";
        let visuals = egui::Visuals::dark();
        let focus = lib.lexicon.span(text, "avoid", false);
        let (job, _) = english_job(&lib, text, focus, 22., &visuals);
        assert_eq!(job.text, text);
        let format = |sample: &str| {
            let i = text.find(sample).unwrap();
            &job.sections
                .iter()
                .find(|s| (s.byte_range.start.0..s.byte_range.end.0).contains(&i))
                .unwrap()
                .format
        };
        for (sample, band, part) in [
            ("I’m", 0, "pronoun"),
            ("’m", 0, "verb"),
            ("going", 0, "expression"),
            ("sell", 0, "verb"),
            ("bike", 0, "noun"),
            ("try", 0, "verb"),
            ("avoid", 1, "verb"),
        ] {
            assert_eq!(format(sample).color, BANDS[band].1, "{sample}");
            assert_eq!(
                format(sample).underline.color,
                part_color(part).unwrap(),
                "{sample}"
            );
        }
        assert!(format("avoid").italics);
        assert_eq!(format("xyzzzy").color, BANDS[BAND_COUNT].1);
        assert_eq!(format("xyzzzy").underline, egui::Stroke::NONE);
        assert_eq!(format("…").color, visuals.strong_text_color());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
