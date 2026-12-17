//! Detailed tense explanations (assets/tense-guides.txt), opened by tapping a
//! tense name on a study card, in the dictionary or in the speaking drills.
use eframe::egui::{self, RichText, Ui};

pub struct Guide {
    pub tag: &'static str,
    pub name: &'static str,
    pub russian: &'static str,
    pub lines: Vec<(&'static str, &'static str)>,
}

pub fn guides() -> &'static [Guide] {
    static GUIDES: std::sync::OnceLock<Vec<Guide>> = std::sync::OnceLock::new();
    GUIDES.get_or_init(|| {
        let mut out: Vec<Guide> = Vec::new();
        for line in include_str!("../assets/tense-guides.txt").lines() {
            if let Some(head) = line.strip_prefix("## ") {
                let mut parts = head.split(" | ");
                out.push(Guide {
                    tag: parts.next().unwrap_or_default().trim(),
                    name: parts.next().unwrap_or_default().trim(),
                    russian: parts.next().unwrap_or_default().trim(),
                    lines: vec![],
                });
            } else if let (false, Some(guide), Some((key, text))) =
                (line.starts_with('#'), out.last_mut(), line.split_once(": "))
            {
                guide.lines.push((key.trim(), text.trim()));
            }
        }
        out
    })
}

pub fn guide(tag: &str) -> Option<&'static Guide> {
    guides().iter().find(|g| g.tag == tag)
}

/// The guide for a speaking-drill tense name (Present perfect → perfect).
pub fn tag_for_drill(tense: &str) -> Option<&'static str> {
    Some(match tense {
        "Present simple" => "pres",
        "Present continuous" => "now",
        "Past simple" => "past",
        "Past continuous" => "pastcont",
        "Present perfect" => "perfect",
        "Past perfect" => "pastperf",
        "Present perfect continuous" => "perfcont",
        "Future with will" => "will",
        "Be going to" => "goingto",
        "Future arrangement" => "arrange",
        _ => return None,
    })
}

fn open_id() -> egui::Id {
    egui::Id::unique("tense-guide-open")
}

/// A tense name that opens its guide when tapped.
pub fn link(ui: &mut Ui, tag: &str, text: &str, size: f32) {
    if guide(tag).is_none() {
        ui.label(RichText::new(text).size(size).strong());
        return;
    }
    let response = ui
        .add(egui::Button::new(RichText::new(format!("{text} · почему?")).size(size).strong()).small())
        .on_hover_text("Why this tense — open the explanation");
    if response.clicked() {
        let tag = tag.to_owned();
        ui.ctx().data_mut(|d| d.insert_temp(open_id(), tag));
    }
}

/// Draw the open guide as a modal window; call once per frame.
pub fn show(ctx: &egui::Context) {
    let Some(tag) = ctx.data(|d| d.get_temp::<String>(open_id())) else {
        return;
    };
    let Some(g) = guide(&tag) else {
        ctx.data_mut(|d| d.remove::<String>(open_id()));
        return;
    };
    let modal = egui::Modal::new(egui::Id::unique("tense-guide")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 48.).clamp(200., 560.));
        ui.label(RichText::new(g.name).size(24.).strong());
        ui.weak(g.russian);
        ui.add_space(6.);
        let mut close = false;
        egui::ScrollArea::vertical()
            .max_height(ctx.content_rect().height() * 0.72)
            .show(ui, |ui| {
                let section = |ui: &mut Ui, key: &str, title: &str| {
                    let items: Vec<_> = g.lines.iter().filter(|(k, _)| *k == key).map(|(_, t)| *t).collect();
                    if items.is_empty() {
                        return;
                    }
                    ui.add_space(8.);
                    ui.label(RichText::new(title).size(16.).strong());
                    for text in items {
                        if key == "example" {
                            let (en, ru) = text.split_once(" | ").unwrap_or((text, ""));
                            ui.label(RichText::new(en).size(15.).italics());
                            ui.weak(ru);
                        } else {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("•");
                                ui.label(RichText::new(text).size(15.));
                            });
                        }
                    }
                };
                section(ui, "form", "Форма");
                section(ui, "use", "Когда используем");
                section(ui, "stress", "Что подчёркивает");
                section(ui, "markers", "Слова-подсказки");
                section(ui, "vs", "Чем отличается");
                section(ui, "mistake", "Типичная ошибка");
                section(ui, "example", "Примеры");
            });
        ui.add_space(8.);
        if ui.add_sized([ui.available_width(), 44.], egui::Button::new("Close")).clicked() {
            close = true;
        }
        close
    });
    if modal.inner || modal.should_close() {
        ctx.data_mut(|d| d.remove::<String>(open_id()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tense_of_the_examples_and_drills_has_a_full_guide() {
        for tag in crate::library::TENSE_ORDER.iter().chain(&["pres"]) {
            let g = guide(tag).unwrap_or_else(|| panic!("guide {tag}"));
            for key in ["form", "use", "stress", "markers", "vs", "mistake", "example"] {
                assert!(g.lines.iter().any(|(k, _)| *k == key), "{tag} lacks {key}");
            }
        }
        assert_eq!(tag_for_drill("Present perfect"), Some("perfect"));
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(open_id(), "perfect".to_owned()));
        let mut out = ctx.run_ui(Default::default(), |ui| show(ui.ctx()));
        out.textures_delta.clear();
    }
}