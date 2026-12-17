//! App pages and widgets moved out of main.rs: the menu, Add word, study
//! limits and the sync settings. They are methods of App like the rest.
use crate::{App, MenuAction, Page, design, library, word_field, library::data_root};
use anyhow::Result;
use eframe::egui::{self, Ui};
use crate::sync;

impl App {
    pub(crate) fn show_add_word(&mut self, ui: &mut Ui) -> Result<()> {
        let mut selected = None;
        let mut search = false;
        let (used, pending, limit) = self.lib.new_quota()?;
        ui.weak(format!(
            "New Study cards today: {used} rated + {pending} waiting · {} left of {limit}",
            limit.saturating_sub(used + pending)
        ));
        design::surface(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label("English word");
            #[cfg(target_os = "android")]
            let field = crate::mobile::edit_field(ui, "English word", &mut self.lookup, false);
            #[cfg(not(target_os = "android"))]
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.lookup)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(14, 10))
                    .hint_text("e.g. remember"),
            );
            if field.changed() {
                self.manual_meaning.clear();
                self.manual_en.clear();
                self.manual_ru.clear();
                self.manual_pos.clear();
                self.meanings.clear();
                self.msg.clear();
            }
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.checkbox(&mut self.study_first, "Study first — put it at the front of the new-card queue")
                .on_hover_text("Otherwise the word joins the end of the queue of new cards.");
            search = (ui
                .add_sized(
                    [ui.available_width(), 44.],
                    egui::Button::new("Look up and add"),
                )
                .clicked()
                || enter)
                && !self.lookup.trim().is_empty();
        });
        if search {
            self.meanings = self.lib.lexicon.lookup(&self.lookup);
            let manual = self
                .lib
                .db
                .prepare(
                    "SELECT word,meaning,pos FROM dictionary_entries WHERE word=? ORDER BY meaning",
                )?
                .query_map([library::normalize(&self.lookup)], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for item in manual {
                if !self.meanings.iter().any(|x| x.0 == item.0 && x.1 == item.1) {
                    self.meanings.push(item);
                }
            }
            match self.meanings.as_slice() {
                [] => self.msg = "No offline entry. Add your own meaning below.".into(),
                [one] => selected = Some(one.clone()),
                _ => self.msg = "Choose the meaning to study.".into(),
            }
        }
        if self.meanings.len() > 1 {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for item in &self.meanings {
                    let (_, meaning, pos) = item;
                    if ui
                        .add_sized(
                            [ui.available_width(), 46.],
                            egui::Button::new(format!("{pos} · {meaning}")).wrap(),
                        )
                        .clicked()
                    {
                        selected = Some(item.clone());
                    }
                }
            });
        }
        let mut manual_add = false;
        egui::CollapsingHeader::new("Add with your own meaning")
            .default_open(self.meanings.is_empty() && !self.lookup.trim().is_empty())
            .show(ui,|ui| {
                ui.weak("Available for any word or phrase. Examples are optional; without them, a word–translation pair is used.");
                word_field(ui,"Russian meaning",&mut self.manual_meaning);
                egui::ComboBox::from_id_salt("manual-part").selected_text(if self.manual_pos.is_empty(){"Part of speech (optional)"}else{&self.manual_pos}).show_ui(ui,|ui| {
                    for pos in ["", "noun", "verb", "adjective", "adverb", "pronoun", "preposition", "conjunction", "phraseologicalUnit", "proper noun"] {
                        ui.selectable_value(&mut self.manual_pos,pos.to_owned(),if pos.is_empty(){"Unspecified"}else{pos});
                    }
                });
                word_field(ui,"English example (optional)",&mut self.manual_en);
                word_field(ui,"Russian example (optional)",&mut self.manual_ru);
                manual_add=ui.add_enabled(!self.lookup.trim().is_empty() && !self.manual_meaning.trim().is_empty(),design::primary("Add to Study")).clicked();
            });
        if manual_add {
            let (id, added) = self.lib.add_manual_word(
                &self.lookup,
                &self.manual_meaning,
                &self.manual_pos,
                &self.manual_en,
                &self.manual_ru,
            )?;
            if self.study_first {
                self.lib.set_priority(&id, 1)?;
            }
            self.reload()?;
            self.preview_id = id;
            self.preview_answer = true;
            self.page = Page::Preview;
            self.msg = if added {
                "Word added"
            } else {
                "Already in My words"
            }
            .into();
        }
        if let Some((word, meaning, _)) = selected {
            let (id, added) = self.lib.add_dictionary_word(&word, &meaning)?;
            if self.study_first {
                self.lib.set_priority(&id, 1)?;
            }
            self.reload()?;
            self.preview_id = id;
            self.preview_answer = true;
            self.page = Page::Preview;
            self.msg = if added {
                "Word added"
            } else {
                "Already in My words"
            }
            .into();
        }
        Ok(())
    }
    pub(crate) fn menu_popup(&self, ui: &Ui, trigger: &egui::Response) -> Option<MenuAction> {
        use MenuAction::*;
        let mut action = None;
        let width = (ui.ctx().content_rect().width() - 48.).min(440.);
        let tile_fill = ui.visuals().widgets.inactive.weak_bg_fill;
        let height = (ui.ctx().content_rect().height() - 98.).max(140.);
        let groups: &[(&str, &[(&str, MenuAction)])] = &[
            (
                "Workspace",
                &[
                    ("Study", Study),
                    ("Speaking drills", Grammar),
                    ("My words", Words),
                    ("Statistics", Statistics),
                    ("Settings", Settings),
                    ("Discover words", Discover),
                ],
            ),
            (
                "Library",
                &[
                    ("Dictionary", Dictionary),
                    ("Phrasal verbs", Phrasal),
                    #[cfg(not(target_os = "android"))]
                    ("Import from RivPlayer", Import),
                    ("Add word", Add),
                    (
                        if cfg!(target_os = "android") {
                            "Sync with computer"
                        } else {
                            "Sync with Android"
                        },
                        AndroidSync,
                    ),
                ],
            ),
        ];
        let popup = egui::Popup::menu(trigger)
            .align(egui::RectAlign::BOTTOM_END)
            .gap(6.)
            .width(width)
            .frame(design::surface(ui));
        popup.show(|ui| {
            ui.set_width(width - 34.);
            ui.set_height(height.min(472.));
            egui::ScrollArea::vertical()
                .max_height(height)
                .show(ui, |ui| {
                    for (index, (section, items)) in groups.iter().enumerate() {
                        if index > 0 {
                            ui.add_space(6.);
                        }
                        ui.label(
                            egui::RichText::new(*section)
                                .size(15.)
                                .color(design::accent(ui))
                                .strong(),
                        );
                        let columns = 2;
                        for row in items.chunks(columns) {
                            ui.columns(columns, |cols| {
                                for (col, &(label, command)) in cols.iter_mut().zip(row) {
                                    let active = match command {
                                        Study => self.page == Page::Study,
                                        Discover => self.page == Page::Discover,
                                        Grammar => self.page == Page::Grammar,
                                        Words => self.page == Page::Words,
                                        Dictionary => self.page == Page::Dictionary,
                                        Phrasal => self.page == Page::Phrasal,
                                        Statistics => {
                                            matches!(
                                                self.page,
                                                Page::Stats
                                                    | Page::TenseStats
                                                    | Page::DiscoveryStats
                                            )
                                        }
                                        _ => false,
                                    };
                                    let fill = if active {
                                        col.visuals().selection.bg_fill
                                    } else {
                                        tile_fill
                                    };
                                    let button =
                                        egui::Button::new(egui::RichText::new(label).size(16.))
                                            .fill(fill)
                                            .corner_radius(9);
                                    if col
                                        .add_sized([col.available_width(), 46.], button)
                                        .clicked()
                                    {
                                        action = Some(command);
                                        col.close();
                                    }
                                }
                            });
                        }
                    }
                    if !self.sync_status.is_empty() {
                        ui.weak(&self.sync_status);
                    }
                });
        });
        action
    }
    /// The share address is stored on this device only, never in the library.
    pub(crate) fn sync_settings(&mut self, ui: &mut Ui) -> Result<()> {
        ui.heading("Sync");
        ui.label("SMB share with the library file, e.g. //192.168.1.10/share. Leave empty to turn sync off.");
        let root = data_root()?.join("VocabularyTrainer");
        let saved = sync::share(&root)?.map(|s| s.to_string()).unwrap_or_default();
        ui.horizontal(|ui| -> Result<()> {
            // Android text input goes through the native dialog; an egui
            // TextEdit never receives the soft keyboard there.
            #[cfg(target_os = "android")]
            ui.allocate_ui(egui::vec2(260., 46.), |ui| {
                crate::mobile::edit_field(ui, "//server/share", &mut self.sync_share, false)
            });
            #[cfg(not(target_os = "android"))]
            ui.add(
                egui::TextEdit::singleline(&mut self.sync_share)
                    .hint_text("//server/share")
                    .desired_width(260.),
            );
            let edited = self.sync_share.trim() != saved;
            if ui.add_enabled(edited, egui::Button::new("Save")).clicked() {
                match sync::set_share(&root, &self.sync_share) {
                    Ok(share) => {
                        self.sync_share = share.as_ref().map(|s| s.to_string()).unwrap_or_default();
                        self.msg = match share {
                            Some(share) => format!("Sync address saved: {share}"),
                            None => "Sync turned off".into(),
                        };
                        self.sync_due = std::time::Instant::now();
                    }
                    Err(e) => self.msg = format!("{e:#}"),
                }
            }
            Ok(())
        })
        .inner?;
        if std::env::var_os("VT_SYNC_SHARE").is_some() {
            ui.weak("VT_SYNC_SHARE overrides this address in the current session.");
        }
        ui.weak("This device only syncs with the library it joined first; a share holding another library is refused.");
        Ok(())
    }
    pub(crate) fn study_limits(&mut self, ui: &mut Ui) -> Result<()> {
        let mut ahead: i64 = self.lib.db.query_row("SELECT learn_ahead FROM study_settings WHERE id=1", [], |r| r.get(0))?;
        let stored = ahead;
        ui.horizontal_wrapped(|ui| {
            ui.label("Learn Ahead");
            for (seconds, label) in [(0, "Off"), (120, "2 min"), (300, "5 min"), (1200, "20 min")] {
                ui.selectable_value(&mut ahead, seconds, label);
            }
        });
        if ahead != stored {
            self.lib.db.execute("UPDATE study_settings SET learn_ahead=? WHERE id=1", [ahead])?;
        }
        ui.weak("Strict by default: early learning steps appear only when enabled and the due queue is empty.");
        let mut limit = self.limit;
        design::study_number(ui, "Daily review limit", &mut limit, 1..=9999);
        if limit != self.limit {
            self.lib.db.execute(
                "UPDATE study_settings SET daily_limit=?,daily_bonus=0,new_bonus=0,bonus_day='' WHERE id=1",
                [limit],
            )?;
            self.reload()?;
        }
        let mut new_limit = self.new_limit;
        design::study_number(ui, "New cards per day", &mut new_limit, 0..=9999);
        if new_limit != self.new_limit {
            self.lib.db.execute(
                "UPDATE study_settings SET new_limit=?,daily_bonus=0,new_bonus=0,bonus_day='' WHERE id=1",
                [new_limit],
            )?;
            self.reload()?;
        }
        if self.limit < 10 * self.new_limit {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Review limit is below 10× new cards: new cards also use the review limit, so they will soon stop appearing. Anki's default is 200 reviews with 20 new.",
            );
        }
        Ok(())
    }
}
