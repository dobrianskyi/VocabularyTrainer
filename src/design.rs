use eframe::egui::{self, Color32, RichText, Ui};

pub fn accent(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(181, 206, 188)
    } else {
        Color32::from_rgb(21, 119, 105)
    }
}
pub fn surface(ui: &Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(ui.visuals().window_fill())
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(14)
        .inner_margin(16)
}
pub fn stats_table(ui: &mut Ui, id: &str, rows: &[(&str, String)]) {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .corner_radius(8)
        .inner_margin(8)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let width = (ui.available_width() - 16.).max(80.);
            let left = (width * 0.48).min(240.);
            let right = width - left;
            egui::Grid::new(id)
                .min_col_width(0.)
                .striped(true)
                .spacing([16., 4.])
                .show(ui, |ui| {
                    for (label, value) in rows {
                        ui.allocate_ui_with_layout(
                            egui::vec2(left, 0.),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_max_width(left);
                                ui.add(egui::Label::new(*label).wrap());
                            },
                        );
                        ui.allocate_ui_with_layout(
                            egui::vec2(right, 0.),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_max_width(right);
                                ui.add(egui::Label::new(RichText::new(value).strong()).wrap());
                            },
                        );
                        ui.end_row();
                    }
                });
        });
}
/// A small button with a painted arrow (the interface font has no arrow
/// glyphs). `direction` is -1 for back, 1 for forward.
pub fn arrow_button(ui: &mut Ui, direction: i8, tooltip: &str, enabled: bool) -> egui::Response {
    let response = ui
        .add_enabled(enabled, egui::Button::new("").min_size(egui::vec2(36., 30.)))
        .on_hover_text(tooltip);
    let center = response.rect.center();
    let dx = direction as f32;
    let stroke = egui::Stroke::new(1.8, ui.style().interact(&response).fg_stroke.color);
    ui.painter()
        .line_segment([center - egui::vec2(7., 0.), center + egui::vec2(7., 0.)], stroke);
    ui.painter().line(
        vec![
            center + egui::vec2(dx * 2., -5.),
            center + egui::vec2(dx * 7., 0.),
            center + egui::vec2(dx * 2., 5.),
        ],
        stroke,
    );
    response
}

pub fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(text)
            .size(17.)
            .color(Color32::from_rgb(11, 40, 36)),
    )
    .fill(Color32::from_rgb(169, 216, 186))
    .corner_radius(10)
}
pub fn rating_buttons(ui: &mut Ui) -> Option<crate::library::Rating> {
    use crate::library::Rating;
    let mut selected = None;
    ui.columns(4, |cols| {
        for (ui, (label, rating)) in cols.iter_mut().zip([
            ("Again", Rating::Again),
            ("Hard", Rating::Hard),
            ("Good", Rating::Good),
            ("Easy", Rating::Easy),
        ]) {
            if ui
                .add_sized(
                    [ui.available_width(), 52.],
                    egui::Button::new(RichText::new(label).size(19.)),
                )
                .on_hover_text(match rating {
                    Rating::Again => "Не вспомнил или ответил неправильно",
                    Rating::Hard => "Ответил правильно, но с большим трудом",
                    Rating::Good => "Ответил правильно с обычным усилием",
                    Rating::Easy => "Ответил правильно сразу, без усилий",
                })
                .clicked()
            {
                selected = Some(rating);
            }
        }
    });
    selected
}

/// Short interval labels for the rating buttons: now, 5m, 3h, 2d, 3w.
pub fn interval_text(mut secs: i64) -> String {
    secs = secs.max(0);
    if secs < 60 {
        return "now".into();
    }
    let minute = (secs as f64 / 60.0).round() as i64;
    if minute < 90 {
        return format!("{minute}m");
    }
    let hour = minute / 60;
    if hour < 24 {
        return format!("{hour}h");
    }
    let day = hour / 24;
    // Anki: whole days below a month, then months and years with one decimal.
    if day < 30 {
        return format!("{day}d");
    }
    let one = |value: f64, unit: &str| {
        let text = format!("{value:.1}");
        format!("{}{unit}", text.strip_suffix(".0").unwrap_or(&text))
    };
    if day < 365 {
        return one(day as f64 / 30.0, "mo");
    }
    one(day as f64 / 365.0, "y")
}

/// Rating buttons with the predicted interval on the first line and a
/// Russian anchor on the second, so every grade is a deliberate choice.
pub fn rating_buttons_intervals(
    ui: &mut Ui,
    items: &[(crate::library::Rating, String)],
) -> Option<crate::library::Rating> {
    use crate::library::Rating;
    let ordered: Vec<_> = [Rating::Again, Rating::Hard, Rating::Good, Rating::Easy]
        .into_iter()
        .filter_map(|rating| items.iter().find(|(r, _)| *r == rating))
        .collect();
    let mut selected = None;
    ui.columns(ordered.len().max(1), |cols| {
        for (ui, (rating, interval)) in cols.iter_mut().zip(ordered) {
            if ui
                .add_sized(
                    [ui.available_width(), 52.],
                    egui::Button::new(RichText::new(format!("{rating:?} · {interval}")).size(18.)),
                )
                .on_hover_text(match rating {
                    Rating::Again => "Не вспомнил или ответил неправильно",
                    Rating::Hard => "Ответил правильно, но с большим трудом",
                    Rating::Good => "Ответил правильно с обычным усилием",
                    Rating::Easy => "Ответил правильно сразу, без усилий",
                })
                .clicked()
            {
                selected = Some(*rating);
            }
        }
    });
    selected
}
pub fn study_number(
    ui: &mut Ui,
    label: &str,
    value: &mut u32,
    range: std::ops::RangeInclusive<u32>,
) {
    ui.horizontal(|ui| {
        ui.label(label);
        #[cfg(target_os = "android")]
        crate::mobile::number_field(ui, label, value, range);
        #[cfg(not(target_os = "android"))]
        ui.add(egui::DragValue::new(value).range(range));
    });
}
pub fn field(ui: &mut Ui, label: &str, text: &mut String) -> bool {
    ui.label(RichText::new(label).size(16.).strong());
    #[cfg(target_os = "android")]
    return crate::mobile::edit_field(ui, label, text, true).changed();
    #[cfg(not(target_os = "android"))]
    let input = egui::TextEdit::multiline(text).desired_rows(2);
    #[cfg(not(target_os = "android"))]
    ui.add(
        input
            .desired_width(f32::INFINITY)
            .font(egui::TextStyle::Body)
            .margin(egui::Margin::symmetric(13, 10)),
    )
    .changed()
}
pub fn configure(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(9., 7.);
        s.spacing.button_padding = egui::vec2(12., 7.);
        s.spacing.interact_size.y = 32.;
        for (name, size) in [
            (egui::TextStyle::Body, 16.),
            (egui::TextStyle::Button, 16.),
            (egui::TextStyle::Small, 13.),
        ] {
            s.text_styles.insert(name, egui::FontId::proportional(size));
        }
        let v = &mut s.visuals;
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = 9.into();
        }
        if v.dark_mode {
            v.panel_fill = Color32::from_gray(23);
            v.window_fill = Color32::from_gray(36);
            v.text_edit_bg_color = Some(Color32::from_gray(25));
            v.weak_text_color = Some(Color32::from_gray(174));
            v.widgets.noninteractive.fg_stroke.color = Color32::from_gray(225);
            v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1., Color32::from_gray(65));
            for (w, c) in [
                (&mut v.widgets.inactive, Color32::from_gray(49)),
                (&mut v.widgets.hovered, Color32::from_gray(65)),
                (&mut v.widgets.active, Color32::from_gray(76)),
            ] {
                w.bg_fill = c;
                w.weak_bg_fill = c;
                w.fg_stroke.color = Color32::from_gray(242);
            }
            v.selection.bg_fill = Color32::from_rgb(58, 84, 66);
        }
    });
}
