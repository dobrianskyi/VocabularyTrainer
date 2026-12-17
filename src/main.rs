mod coverage;
mod design;
mod dictionary;
mod discovery;
mod grammar;
mod learning;
mod problem;
mod lexicon;
mod library;
mod statistics;
mod study;
mod sync;
mod verbs;
mod tense_guide;
mod timing;
mod word_hover;
mod wordbook;
use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, Ui};
use library::{Entry, Library, data_root};
use std::collections::HashMap;
#[derive(Clone, Copy, Debug, PartialEq)]
enum Page {
    Discover,
    DiscoveryStats,
    Settings,
    Grammar,
    Study,
    Preview,
    Words,
    Edit,
    AddWord,
    Stats,
    TenseStats,
    Dictionary,
}
#[derive(Clone, Copy)]
enum MenuAction {
    Discover,
    Settings,
    Grammar,
    Study,
    Words,
    Statistics,
    #[cfg(not(target_os = "android"))]
    Import,
    Add,
    AndroidSync,
    Dictionary,
}

struct App {
    discovery: discovery::Discovery,
    statistics: statistics::View,
    wordbook: wordbook::View,
    coverage: coverage::View,
    /// Pages visited before the current one, for the Back button.
    history: Vec<Page>,
    /// The current page change comes from Back and is not recorded.
    going_back: bool,
    /// Attentive time on the current card (see timing.rs).
    clock: timing::AnswerClock,
    reverse: bool,
    grammar: grammar::Drill,
    syncing: Option<std::thread::JoinHandle<Result<bool>>>,
    sync_status: String,
    show_sync_result: bool,
    undo_grace: std::time::Instant,
    sync_due: std::time::Instant,
    sync_changes: u64,
    synced_once: bool,
    /// The share address being edited in Settings.
    sync_share: String,
    tense_stats: Option<grammar::Statistics>,
    tense_stats_key: Option<(u64, i64)>,
    lib: Library,
    rows: Vec<Entry>,
    page: Page,
    reveal: bool,
    hint: bool,
    msg: String,
    notes: problem::Details,
    edit: Entry,
    options: Vec<(String, String, String, bool)>,
    lookup: String,
    /// Add word: put the new word at the front of the new-card queue.
    study_first: bool,
    manual_meaning: String,
    manual_en: String,
    manual_ru: String,
    manual_pos: String,
    meanings: Vec<(String, String, String)>,
    filter: String,
    band: usize,
    replay: std::collections::VecDeque<(String, bool)>,
    replay_filter: learning::RepeatFilter,
    active: String,
    day: chrono::NaiveDate,
    limit: u32,
    done: u32,
    new_limit: u32,
    new_done: u32,
    preview_id: String,
    preview_answer: bool,
    preview_for: (String, bool),
    preview_items: Vec<(crate::library::Rating, String)>,
    example_alt: HashMap<String, Vec<(String, String, String)>>,
    /// Card that just became a leech: id, word, lapses.
    leech: Option<(String, String, i64)>,
}
fn word_field(ui: &mut Ui, label: &str, value: &mut String) {
    #[cfg(target_os = "android")]
    crate::mobile::edit_field(ui, label, value, true);
    #[cfg(not(target_os = "android"))]
    {
        ui.label(label);
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(label)
                .desired_width(ui.available_width()),
        );
    }
}

impl App {
    /// `force` marks an explicit request from the menu (see `sync::run`).
    fn start_sync(&mut self, force: bool) -> Result<()> {
        if std::env::var_os("VT_SYNC_DISABLED").is_some() {
            self.sync_status = "Sync disabled in this session".into();
            return Ok(());
        }
        if self.syncing.is_none() {
            let root = data_root()?.join("VocabularyTrainer");
            if sync::share(&root)?.is_none() {
                self.sync_status = "Sync is off · enter the share address in Settings".into();
                self.sync_due = std::time::Instant::now() + std::time::Duration::from_secs(60);
                return Ok(());
            }
            self.sync_changes = self.lib.db.total_changes();
            self.sync_status = "Syncing library…".into();
            let folder = sync::folder()?;
            self.syncing = Some(std::thread::spawn(move || sync::run(&root, &folder, force)));
        }
        Ok(())
    }
    fn poll_sync(&mut self) -> Result<()> {
        use std::time::{Duration, Instant};
        if std::env::var_os("VT_SYNC_DISABLED").is_some() {
            return Ok(());
        }
        if self.syncing.as_ref().is_some_and(|w| w.is_finished()) {
            let result = self
                .syncing
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Sync worker stopped")));
            self.synced_once = result.is_ok();
            self.sync_due = Instant::now() + Duration::from_secs(60);
            match result {
                Ok(changed) => {
                    self.sync_status = format!("Last synced at {}", Local::now().format("%H:%M"));
                    if changed {
                        self.lib.refresh_dictionary()?;
                        #[cfg(target_os = "android")]
                        crate::mobile::schedule_translation()?;
                        self.reload()?;
                    }
                }
                Err(e) => {
                    // A pull can commit before the subsequent upload loses its connection.
                    self.lib.refresh_dictionary()?;
                    self.reload()?;
                    self.sync_status = format!("Sync pending · {e:#}");
                }
            }
            if self.show_sync_result {
                self.msg = self.sync_status.clone();
                self.show_sync_result = false;
            }
        }
        if self.syncing.is_none() {
            if self.sync_changes != self.lib.db.total_changes() {
                self.sync_due = self.sync_due.min(Instant::now() + Duration::from_secs(4));
            }
            if Instant::now() >= self.sync_due.max(self.undo_grace) {
                self.start_sync(false)?;
            }
        }
        Ok(())
    }
    fn reload(&mut self) -> Result<()> {
        let reverse = self.lib.db.query_row(
            "SELECT reverse FROM presentation_settings WHERE id=1",
            [],
            |r| r.get(0),
        )?;
        if reverse != self.reverse {
            self.reverse = reverse;
            self.active.clear();
            self.reveal = false;
            self.preview_answer = false;
            self.hint = false;
            self.grammar.hide_answer();
        }
        let rows = self.lib.rows()?;
        // An offline duplicate can acquire the other device's ID on any reload.
        let remap = |id: &mut String| {
            if id.is_empty() || rows.iter().any(|row| row.id == *id) {
                return;
            }
            if let Some(old) = self.rows.iter().find(|row| row.id == *id)
                && let Some(merged) = rows
                    .iter()
                    .find(|row| row.word == old.word && row.meaning == old.meaning)
            {
                id.clone_from(&merged.id);
            }
        };
        remap(&mut self.preview_id);
        remap(&mut self.active);
        for (id, _) in &mut self.replay {
            remap(id);
        }
        remap(&mut self.edit.id);
        if self.page == Page::Discover {
            self.discovery.refresh(&self.lib, self.reverse)?;
        }
        self.rows = rows;
        self.preview_for.0.clear();
        (self.limit, self.done) = self.lib.review_budget()?;
        (self.new_limit, self.new_done) = self.lib.new_progress()?;
        self.lib.new_bonus_today()?;
        self.day = library::study_day(Utc::now());
        self.tense_stats = None;
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    fn import(&mut self) -> Result<()> {
        let (transferred, added) = self.lib.import()?;
        let enriched = self.lib.enrich();
        self.reload()?;
        enriched?;
        self.msg = if transferred > 0 {
            format!("Imported {transferred} from RivPlayer · {added} new cards")
        } else {
            "No words waiting in RivPlayer".into()
        };
        Ok(())
    }
    // A star in a dictionary card drops that sense straight into study.
    /// A star (add or remove) or Study first pressed on a word card.
    fn apply_pick(&mut self, pick: &wordbook::Pick) -> Result<()> {
        if pick.first {
            let first: Option<String> = self
                .lib
                .db
                .query_row(
                    "SELECT id FROM cards WHERE word=? AND meaning=? AND priority=1",
                    rusqlite::params![library::normalize(&pick.word), library::normalize(&pick.meaning)],
                    |r| r.get(0),
                )
                .ok();
            if let Some(id) = first {
                self.lib.set_priority(&id, 0)?;
                self.msg = format!("{} is back in the normal queue", pick.word);
            } else {
                self.lib.study_first(&pick.word, &pick.meaning)?;
                self.msg = format!("{} will come first in Study", pick.word);
            }
            self.reload()?;
            Ok(())
        } else {
            self.add_hovered(&pick.word, &pick.meaning)
        }
    }
    fn add_hovered(&mut self, word: &str, meaning: &str) -> Result<()> {
        let studying = self.lib.toggle_study(word, meaning)?;
        self.reload()?;
        self.msg = if studying {
            format!("Added {word} to study")
        } else {
            format!("Removed {word} from study")
        };
        Ok(())
    }
    /// Swap the practice sentence for another one with the same word and
    /// meaning. The choice is saved, so the next review shows it too.
    fn swap_example(&mut self, e: &Entry, direction: i8) -> Result<bool> {
        let alts = self.example_alt.entry(e.id.clone()).or_default();
        if !alts.iter().any(|(en, _, _)| en == &e.en) {
            *alts = self
                .lib
                .example_alts(&e.word, &e.meaning, &e.context, &e.en, Some(&e.pos))?;
            alts.insert(0, (e.en.clone(), e.ru.clone(), e.credit.clone()));
        }
        if alts.len() < 2 {
            self.msg = "No other examples — add your own in Edit.".into();
            return Ok(false);
        }
        let current = alts.iter().position(|(en, _, _)| en == &e.en).unwrap();
        let next = (current as isize + direction as isize).rem_euclid(alts.len() as isize) as usize;
        let (en, ru, credit) = &alts[next];
        self.lib.db.execute(
            "UPDATE cards SET en=?,ru=?,credit=? WHERE id=?",
            rusqlite::params![en, ru, credit, e.id],
        )?;
        self.reload()?;
        self.msg = "New example".into();
        Ok(true)
    }
    fn open_add_word(&mut self) {
        self.lookup.clear();
        self.manual_meaning.clear();
        self.manual_en.clear();
        self.manual_ru.clear();
        self.manual_pos.clear();
        self.meanings.clear();
        self.msg.clear();
        self.page = Page::AddWord;
    }

    fn show_add_word(&mut self, ui: &mut Ui) -> Result<()> {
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
    fn editor(&mut self, e: Entry) -> Result<()> {
        // Suggest alternatives at once: pick the sentence you like instead
        // of typing your own.
        self.options = self.lib.suggest(&e.word, &e.meaning, &e.context)?;
        self.notes = problem::load(&self.lib.db, &e.id)?;
        self.edit = e;
        self.page = Page::Edit;
        self.msg.clear();
        if self.options.is_empty() {
            self.msg = "No matching examples. Enter your own sentence.".into();
        }
        Ok(())
    }
    fn menu_popup(&self, ui: &Ui, trigger: &egui::Response) -> Option<MenuAction> {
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
    /// Return to the previous page.
    fn go_back(&mut self) {
        if let Some(page) = self.history.pop() {
            self.page = page;
            self.going_back = true;
            self.msg.clear();
        }
    }
    fn navigation(&mut self, ui: &mut Ui) -> Result<()> {
        use MenuAction::*;
        let mut action = None;
        let compact = ui.available_width() < 480.;
        ui.horizontal(|ui| {
            let title = match self.page {
                Page::Study => "Study".to_owned(),
                Page::Discover => "Discover words".into(),
                Page::Settings => "Settings".into(),
                Page::Grammar => "Speaking drills".into(),
                Page::Words => "My words".into(),
                Page::Stats | Page::TenseStats | Page::DiscoveryStats => "Statistics".into(),
                Page::Edit => "Edit card".into(),
                Page::AddWord => "Add word".into(),
                Page::Preview => "Card preview".into(),
                Page::Dictionary => "Dictionary".into(),
            };
            let title = egui::RichText::new(title)
                .size(if compact { 22. } else { 25. })
                .strong();
            if !self.history.is_empty() {
                let back = ui
                    .add_sized([46., 46.], egui::Button::new(""))
                    .on_hover_text("Back");
                // Drawn, not a glyph: the interface font has no arrows.
                let center = back.rect.center();
                let stroke = egui::Stroke::new(2., ui.style().interact(&back).fg_stroke.color);
                ui.painter().line_segment([center + egui::vec2(-8., 0.), center + egui::vec2(8., 0.)], stroke);
                ui.painter().line(
                    vec![center + egui::vec2(-2., -6.), center + egui::vec2(-8., 0.), center + egui::vec2(-2., 6.)],
                    stroke,
                );
                if back.clicked() {
                    self.go_back();
                }
            }
            // On a phone the search bar takes the place of the page title.
            if !compact {
                ui.heading(title);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let trigger = ui.add_sized(
                    [108., 46.],
                    egui::Button::new(egui::RichText::new("    Menu").size(17.)),
                );
                let left = trigger.rect.left() + 12.;
                let mid = trigger.rect.center().y;
                let stroke = egui::Stroke::new(1.7, ui.style().interact(&trigger).fg_stroke.color);
                for dy in [-5., 0., 5.] {
                    ui.painter().line_segment(
                        [egui::pos2(left, mid + dy), egui::pos2(left + 17., mid + dy)],
                        stroke,
                    );
                }
                action = self.menu_popup(ui, &trigger);
                if !compact && self.page == Page::Grammar && ui.button("Grammar stats").clicked() {
                    self.page = Page::TenseStats;
                }
                let width = (ui.available_width() - 8.).min(if compact { 600. } else { 420. });
                if self.wordbook.search_bar(ui, width) {
                    self.page = Page::Dictionary;
                }
            });
        });
        if let Some(command) = action {
            self.msg.clear();
            match command {
                Study => {
                    self.page = Page::Study;
                    self.active.clear();
                }
                Discover => {
                    self.discovery.refresh(&self.lib, self.reverse)?;
                    self.page = Page::Discover;
                }
                Settings => self.page = Page::Settings,
                Grammar => self.page = Page::Grammar,
                Words => self.page = Page::Words,
                Dictionary => {
                    self.page = Page::Dictionary;
                    self.wordbook.focus();
                }
                Statistics => {
                    self.page = if self.page == Page::Grammar {
                        Page::TenseStats
                    } else {
                        Page::Stats
                    }
                }
                Add => self.open_add_word(),
                #[cfg(not(target_os = "android"))]
                Import => self.import()?,
                AndroidSync => {
                    self.start_sync(true)?;
                    self.msg = self.sync_status.clone();
                    self.show_sync_result = true;
                }
            }
        }
        Ok(())
    }
    /// The share address is stored on this device only, never in the library.
    fn sync_settings(&mut self, ui: &mut Ui) -> Result<()> {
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
    fn study_limits(&mut self, ui: &mut Ui) -> Result<()> {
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
    fn word_statistics(&mut self, ui: &mut Ui) -> Result<()> {
        if self.coverage.summary(ui, &self.lib)? {
            self.page = Page::DiscoveryStats;
        }
        ui.add_space(12.);
        let leeches = self.lib.leeches()?;
        if !leeches.is_empty() {
            ui.heading("Leeches");
            ui.weak(format!(
                "Forgotten {} or more times after being learned (Anki's leech threshold).",
                library::LEECH_LAPSES
            ));
            for (id, word, meaning, lapses, paused) in leeches {
                ui.horizontal_wrapped(|ui| -> Result<()> {
                    ui.label(format!("{word} — {meaning} · {lapses} lapses"));
                    if ui.small_button("Improve").clicked()
                        && let Some(e) = self.rows.iter().find(|e| e.id == id).cloned()
                    {
                        self.editor(e)?;
                    }
                    if paused {
                        ui.weak("paused");
                    } else if ui.small_button("Pause").clicked() {
                        self.lib.set_priority(&id, -1)?;
                        self.reload()?;
                    }
                    Ok(())
                })
                .inner?;
            }
            ui.add_space(12.);
        }
        ui.heading("Card statistics (Anki)");
        self.statistics.show(ui, &self.lib)
    }
    fn replay_today(&mut self, ui: &mut Ui, width: f32) {
        while let Some((id, reverse)) = self.replay.front() {
            let Some(e) = self.rows.iter().find(|e| e.id == *id) else {
                self.replay.pop_front();
                self.reveal = false;
                continue;
            };
            let mut stop = false;
            ui.horizontal(|ui| {
                ui.label(format!("Repeat · {} left · No stats", self.replay.len()));
                stop = ui.button("Exit").clicked();
            });
            egui::ScrollArea::vertical()
                .id_salt(("replay", id, reverse))
                .auto_shrink([false, false])
                .max_height((ui.available_height() - 72.).max(50.))
                .show(ui, |ui| study::card(ui, &self.lib, e, self.reveal, false, *reverse, None));
            let label = if !self.reveal { "Show answer" } else if self.replay.len() == 1 { "Finish" } else { "Next" };
            let advance = ui.add_sized([width, 52.], design::primary(label)).clicked()
                || (!ui.ctx().egui_wants_keyboard_input() && ui.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter)));
            if stop {
                self.replay.clear();
                self.reveal = false;
            } else if advance {
                if self.reveal {
                    self.replay.pop_front();
                }
                self.reveal = !self.reveal;
            }
            return;
        }
    }
    fn today_review_events(&self) -> Result<Vec<learning::ReviewEvent>> {
        let mut stmt = self.lib.db.prepare("SELECT card,reverse,reviewed,rating FROM word_history ORDER BY reviewed,seq")?;
        Ok(stmt.query_map([], |r| Ok(learning::ReviewEvent {
            id: r.get(0)?, reverse: r.get(1)?, at: r.get(2)?, rating: r.get(3)?,
        }))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }
    fn show(&mut self, ui: &mut Ui) -> Result<()> {
        let panel_width = ui.available_width();
        if self.day != library::study_day(Utc::now()) {
            self.replay.clear();
            self.active.clear();
            self.reload()?;
        }
        #[cfg(target_os = "android")]
        if crate::mobile::resumed() {
            self.reload()?;
            self.sync_due = std::time::Instant::now();
        }
        #[cfg(target_os = "android")]
        if let Some(error) = crate::mobile::translation_error() {
            self.msg = error;
        }
        #[cfg(not(target_os = "android"))]
        {
            let (translated, error) = library::translation_status();
            if let Some(error) = error {
                self.msg = error;
            }
            if translated {
                self.reload()?;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        self.poll_sync()?;
        self.navigation(ui)?;
        ui.separator();
        if !self.msg.is_empty() {
            ui.label(&self.msg);
        }
        ui.add_space(12.);
        if self.page != Page::Study {
            self.replay.clear();
            self.active.clear();
        }
        if matches!(
            self.page,
            Page::Stats | Page::TenseStats | Page::DiscoveryStats
        ) {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                ui.selectable_value(&mut self.page, Page::Stats, "Vocabulary");
                ui.selectable_value(&mut self.page, Page::TenseStats, "Grammar");
                ui.selectable_value(&mut self.page, Page::DiscoveryStats, "Word coverage");
                if self.page == Page::TenseStats {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Back to drills").clicked() {
                            self.page = Page::Grammar;
                        }
                    });
                }
            });
            ui.add_space(6.);
        }
        if self.page != Page::TenseStats {
            self.tense_stats = None;
        }
        match self.page {
            Page::Study => {
                if !self.replay.is_empty() {
                    self.replay_today(ui, panel_width);
                    return Ok(());
                }
                if let Some((id, word, lapses)) = self.leech.clone() {
                    let mut close = false;
                    design::surface(ui).show(ui, |ui| -> Result<()> {
                        ui.set_width(ui.available_width());
                        ui.colored_label(egui::Color32::YELLOW, format!(
                            "«{word}» is a leech: forgotten {lapses} times after being learned. \
                             It costs many reviews; a clearer example or a pause usually helps."
                        ));
                        ui.horizontal_wrapped(|ui| -> Result<()> {
                            if ui.button("Improve word").clicked() {
                                if let Some(e) = self.rows.iter().find(|e| e.id == id).cloned() {
                                    self.editor(e)?;
                                }
                                close = true;
                            }
                            if ui.button("Pause the word").clicked() {
                                self.lib.set_priority(&id, -1)?;
                                self.reload()?;
                                close = true;
                            }
                            if ui.button("Keep studying").clicked() {
                                close = true;
                            }
                            Ok(())
                        }).inner
                    }).inner?;
                    if close {
                        self.leech = None;
                    }
                    ui.add_space(8.);
                }
                let now = Utc::now().timestamp();
                let ahead: i64 = self.lib.db.query_row("SELECT learn_ahead FROM study_settings WHERE id=1", [], |r| r.get(0))?;
                let start_day = library::day_start(Utc::now());
                let review_done: u32 = self.lib.db.query_row(
                    "SELECT count(*) FROM active_word_history WHERE reviewed>=? AND coalesce(json_extract(log,'$.review_kind'),'review')='review'",
                    [start_day], |r| r.get(0),
                )?;
                let progress = learning::study_summary(&self.rows, now, self.new_done, self.new_limit, review_done, self.limit);
                let pending_new = self.rows.iter().any(|e| e.priority >= 0 && e.reviews == 0 && !e.ru.is_empty() && e.due <= now);
                let can_undo = self.lib.can_undo_grade()?;
                let mut undo = false;
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("New {}/{}", progress.new_done, progress.new_limit));
                    ui.label(format!("Learning {}", progress.learning_total));
                    ui.label(format!("Reviews {}/{}", progress.review_done, progress.review_done as usize + progress.review_due));
                    undo = ui.add_enabled(can_undo, egui::Button::new("Undo"))
                        .on_hover_text("Undo last grade before sync (up to 10 minutes)").clicked();
                });
                if undo {
                    let (card, reverse) = self.lib.undo_last_grade()?;
                    self.undo_grace = std::time::Instant::now();
                    self.active = if reverse == self.reverse { card } else { String::new() };
                    self.clock.restart();
                    self.reveal = false;
                    self.hint = false;
                    self.leech = None;
                    self.msg.clear();
                    self.reload()?;
                    return Ok(());
                }
                if pending_new && (self.new_done >= self.new_limit || self.done >= self.limit) {
                    let add = ui.horizontal_wrapped(|ui| {
                        ui.label(format!("Due in 1 / 3 / 7 days: {} / {} / {}",
                            learning::forecast_reviews(&self.rows, now, 1),
                            learning::forecast_reviews(&self.rows, now, 3),
                            learning::forecast_reviews(&self.rows, now, 7)));
                        ui.button("+5 new").clicked()
                    }).inner;
                    if add {
                        self.lib.add_more_words_today(5)?;
                        self.reload()?;
                        return Ok(());
                    }
                }
                let due = learning::queue_with_ahead(
                    &self.rows,
                    now,
                    self.limit.saturating_sub(self.done) as usize,
                    self.new_limit.saturating_sub(self.new_done) as usize,
                    ahead,
                );
                egui::CollapsingHeader::new("Review forecast · active direction").show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (days, label) in [(1, "Tomorrow"), (3, "In 3 days"), (7, "In 7 days")] {
                            ui.label(format!("{label}: {} reviews", learning::forecast_reviews(&self.rows, now, days)));
                        }
                    });
                    ui.weak("Scheduled review cards only; new cards and intraday learning steps are excluded.");
                });
                if let Some(next) = self.rows.iter()
                    .filter(|e| e.priority >= 0 && e.reviews > 0 && e.step < 2 && e.due > now && !e.ru.is_empty())
                    .map(|e| e.due).min()
                {
                    ui.weak(format!("Next learning step in {}:{:02}", (next - now) / 60, (next - now) % 60));
                }
                let mut start_replay = false;
                ui.horizontal_wrapped(|ui| {
                    let start = library::day_start(Utc::now());
                    let answered = self.rows.iter().any(|e| {
                        [e.last_review, e.other_last_review].into_iter().flatten()
                            .any(|t| (start..=now).contains(&t))
                    });
                    egui::ComboBox::from_id_salt("study-repeat-filter")
                        .selected_text(match self.replay_filter {
                            learning::RepeatFilter::All => "Repeat: All today",
                            learning::RepeatFilter::Again => "Repeat: Again",
                            learning::RepeatFilter::AgainHard => "Repeat: Again + Hard",
                            learning::RepeatFilter::NewFirstRatedToday => "Repeat: New today",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.replay_filter, learning::RepeatFilter::All, "All answered today");
                            ui.selectable_value(&mut self.replay_filter, learning::RepeatFilter::Again, "Only Again today");
                            ui.selectable_value(&mut self.replay_filter, learning::RepeatFilter::AgainHard, "Again + Hard today");
                            ui.selectable_value(&mut self.replay_filter, learning::RepeatFilter::NewFirstRatedToday, "New, first rated today");
                        });
                    start_replay = ui.add_enabled(answered, egui::Button::new("Repeat · No stats")).clicked();
                });
                if start_replay {
                    self.msg.clear();
                    self.replay = if self.replay_filter == learning::RepeatFilter::All {
                        learning::replay(&self.rows, now)
                    } else {
                        learning::replay_filtered(&self.today_review_events()?, now, self.replay_filter)
                    };
                    self.reveal = false;
                    if self.replay.is_empty() { self.msg = "No answers match this filter today".into(); }
                }
                if !self.replay.is_empty() {
                    return Ok(());
                }
                // Only one direction is studied at a time; the other one keeps
                // accumulating due reviews silently otherwise.
                let other = self.rows.iter().filter(|e| {
                    e.priority >= 0 && e.other_reviews > 0 && e.other_due.is_some_and(|t| t <= now)
                }).count();
                if other > 0 {
                    ui.colored_label(egui::Color32::YELLOW, format!(
                        "{other} reviews are due in the other direction ({}). Switch it in Settings, Practice direction.",
                        if self.reverse { "Russian → English" } else { "English → Russian" }
                    ));
                }
                // Finish the visible card when another word becomes due during an answer.
                let selected = due
                    .iter()
                    .copied()
                    .find(|e| e.id == self.active)
                    .or_else(|| {
                        self.rows.iter().find(|e| {
                            e.id == self.active
                                && self.done < self.limit
                                && e.priority >= 0
                                && e.due <= now
                                && !e.ru.is_empty()
                        })
                    })
                    .or_else(|| due.first().copied());
                if let Some(mut e) = selected.cloned() {
                    if self.active != e.id {
                        e.views = self.lib.record_view(&e.id, e.reverse)?;
                        if let Some(row) = self.rows.iter_mut().find(|row| row.id == e.id) {
                            row.views = e.views;
                        }
                        self.active = e.id.clone();
                        self.clock.restart();
                        self.reveal = false;
                        self.hint = false;
                    }
                    if self.preview_for != (e.id.clone(), self.hint) {
                        self.preview_for = (e.id.clone(), self.hint);
                        let hinted = self.hint;
                        self.preview_items = match self.lib.rating_preview(&e, hinted) {
                            Ok((_step, rows)) => rows
                                .into_iter()
                                .map(|(r, secs)| (r, design::interval_text(secs)))
                                .collect(),
                            Err(_) => vec![],
                        };
                    }
                    let height = (ui.available_height() - 110.).max(50.);
                    let mut swap = 0;
                    egui::ScrollArea::vertical()
                        .id_salt(("card", &e.id))
                        .auto_shrink([false, false])
                        .max_height(height)
                        .show(ui, |ui| {
                            study::card(
                                ui,
                                &self.lib,
                                &e,
                                self.reveal,
                                self.hint,
                                self.reverse,
                                Some(&mut swap),
                            );
                            study::statistics(ui, &self.lib, &e);
                        });
                    if swap != 0 {
                        if let Err(err) = self.swap_example(&e, swap) {
                            self.msg = err.to_string();
                        }
                        ui.ctx().request_repaint();
                    }
                    ui.add_space(6.);
                    ui.separator();
                    let mut grade = None;
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(6, 4))
                        .show(ui, |ui| {
                            ui.set_width((panel_width - 12.).max(1.));
                            ui.spacing_mut().item_spacing.x = 12.;
                            if self.reveal {
                                if self.preview_items.is_empty() {
                                    grade = design::rating_buttons(ui);
                                } else {
                                    grade =
                                        design::rating_buttons_intervals(ui, &self.preview_items);
                                }
                                ui.weak("Again — не вспомнил · Hard — правильный ответ с трудом.");
                            } else {
                                if ui
                                    .add_sized(
                                        [ui.available_width(), 52.],
                                        design::primary("Show answer"),
                                    )
                                    .clicked()
                                {
                                    self.reveal = true;
                                }
                            }
                        });
                    // Anki keys: Space/Enter shows the answer, 1–4 grade it.
                    if !ui.ctx().egui_wants_keyboard_input() {
                        ui.input(|i| {
                            if !self.reveal {
                                if i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter) {
                                    self.reveal = true;
                                }
                            } else if grade.is_none() {
                                use library::Rating::*;
                                for (key, rating) in [(egui::Key::Num1, Again), (egui::Key::Num2, Hard),
                                    (egui::Key::Num3, Good), (egui::Key::Num4, Easy)] {
                                    if i.key_pressed(key) {
                                        grade = Some(rating);
                                    }
                                }
                            }
                        });
                    }
                    if self.reveal {
                        self.clock.reveal();
                    }
                    if let Some(r) = grade {
                        let was_review = e.step >= 2 && e.reviews > 0;
                        let timing = self.clock.finish();
                        self.lib.grade_timed(&e, r, false, Some(&timing))?;
                        // The next review shows the word in another sentence and tense.
                        if r != library::Rating::Again {
                            self.lib.rotate_example(&e)?;
                        }
                        // Allow time to correct a mistap before automatic publication.
                        self.undo_grace = std::time::Instant::now() + std::time::Duration::from_secs(30);
                        if r == library::Rating::Again && was_review {
                            let lapses = self.lib.lapses(&e.id, e.reverse)?;
                            if Library::is_new_leech(lapses) {
                                self.leech = Some((e.id.clone(), e.word.clone(), lapses));
                            }
                        }
                        self.preview_for.0.clear();
                        self.active.clear();
                        self.reload()?;
                        self.reveal = false;
                        self.hint = false;
                    }
                } else {
                    self.active.clear();
                    ui.heading(if self.done >= self.limit {
                        "Daily session complete"
                    } else if self.new_done >= self.new_limit
                        && self.rows.iter().any(|e| {
                            e.reviews == 0 && e.priority >= 0 && !e.ru.is_empty() && e.due <= now
                        })
                    {
                        "Daily new-card limit reached"
                    } else if self.rows.is_empty() {
                        "No cards yet"
                    } else {
                        "All caught up"
                    });
                    if due.is_empty()
                        && let Some(t) = self
                            .rows
                            .iter()
                            .filter(|e| {
                                e.priority >= 0
                                    && e.due > now
                                    && (e.step < 2 || self.done < self.limit)
                                    && !e.ru.is_empty()
                            })
                            .map(|e| e.due)
                            .min()
                            .and_then(|t| DateTime::from_timestamp(t, 0))
                    {
                        ui.label(format!(
                            "Next review: {}",
                            t.with_timezone(&Local).format("%d.%m %H:%M")
                        ));
                    }
                    let scheduled = due.len();
                    let action = |ui: &mut Ui, label: &str| {
                        ui.add_sized([ui.available_width(), 46.], egui::Button::new(label))
                            .clicked()
                    };
                    if scheduled == 0 && action(ui, "Discover words") {
                        self.discovery.refresh(&self.lib, self.reverse)?;
                        self.page = Page::Discover;
                    }
                    if self.rows.iter().any(|r| r.ru.is_empty())
                        && ui.button("Find sentences").clicked()
                    {
                        self.page = Page::Words;
                    }
                }
            }
            Page::TenseStats => {
                let key = (self.lib.db.total_changes(), Utc::now().timestamp() / 60);
                if self.tense_stats.is_none() || self.tense_stats_key != Some(key) {
                    self.tense_stats = Some(grammar::Statistics::load(&self.lib.db)?);
                    self.tense_stats_key = Some(key);
                }
                if let Some(stats) = &self.tense_stats {
                    stats.show(ui);
                }
            }
            Page::Stats => {
                egui::ScrollArea::both()
                    .id_salt("vocabulary-statistics")
                    .show(ui, |ui| self.word_statistics(ui))
                    .inner?;
            }
            Page::Settings => {
                egui::ScrollArea::vertical()
                    .id_salt("settings")
                    .show(ui, |ui| -> Result<()> {
                        ui.heading("Practice direction");
                        let mut reverse = self.reverse;
                        if ui.checkbox(&mut reverse, "English to Russian").changed() {
                            self.lib.db.execute(
                                "UPDATE presentation_settings SET reverse=? WHERE id=1",
                                [reverse],
                            )?;
                            self.reload()?;
                        }
                        ui.add_space(12.);
                        ui.label("Applies to Study, Speaking drills and Discover words.");
                        ui.add_space(12.);
                        ui.heading("Study limits");
                        self.study_limits(ui)?;
                        ui.add_space(12.);
                        ui.heading("FSRS");
                        let (mut personal, trained, result) = self.lib.fsrs_status()?;
                        if ui.checkbox(&mut personal, "Personalize FSRS from my review history").changed() {
                            self.lib.set_personalized(personal)?;
                            self.reload()?;
                        }
                        ui.weak(match trained {
                            Some(items) => format!("Using personal weights trained on {items} reviews."),
                            None => "Using Anki's FSRS-6 default weights.".into(),
                        });
                        ui.weak("After 200 eligible examples, weights are checked at most weekly with 100 new examples and kept only if predictions improve.");
                        let examples: i64 = self.lib.db.query_row(
                            "SELECT coalesce(sum(n-1),0) FROM (SELECT count(*) n FROM word_history GROUP BY card,reverse)",
                            [], |r| r.get(0),
                        )?;
                        ui.label(format!("Personalization data: {examples}/200 eligible examples{}", if examples >= 200 { " · threshold reached" } else { " · collecting" }));
                        if !result.is_empty() {
                            ui.weak(format!("Last optimization: {result}"));
                        }
                        ui.add_space(12.);
                        ui.heading("Parts of speech");
                        ui.label("Word colours show frequency. Underlines show parts of speech.");
                ui.horizontal_wrapped(|ui| {
                            for pos in [
                                "noun",
                                "verb",
                                "adjective",
                                "expression",
                                "pronoun",
                                "article",
                                "determiner",
                                "adverb",
                                "conjunction",
                                "interjection",
                                "preposition",
                                "postposition",
                                "numeral",
                                "particle",
                            ] {
                                study::part_label(ui, pos, study::part_color(pos).unwrap());
                            }
                        });
                        ui.add_space(12.);
                        self.sync_settings(ui)?;
                        Ok(())
                    })
                    .inner?;
            }
            Page::Discover => {
                if self.discovery.show(ui, &self.lib)? {
                    self.reload()?;
                }
            }
            Page::DiscoveryStats => {
                if self.coverage.show(ui, &self.lib)? {
                    self.reload()?;
                }
            }
            Page::Grammar => self.grammar.show(ui, &self.lib, self.reverse)?,
            Page::AddWord => self.show_add_word(ui)?,
            Page::Dictionary => {
                if let Some(pick) = self.wordbook.show(ui, &self.lib) {
                    self.apply_pick(&pick)?;
                }
            }
            Page::Words => {
                if ui
                    .add_sized([128., 44.], egui::Button::new("Add word"))
                    .clicked()
                {
                    self.open_add_word();
                    return Ok(());
                }
                #[cfg(target_os = "android")]
                crate::mobile::edit_field(ui, "Search words or meanings", &mut self.filter, false);
                #[cfg(not(target_os = "android"))]
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter)
                        .desired_width(f32::INFINITY)
                        .margin(egui::Margin::symmetric(14, 10))
                        .hint_text("Search words or meanings"),
                );
                let bands = std::iter::once("All bands").chain(study::BANDS.iter().map(|b| b.0));
                egui::ComboBox::from_label("Frequency")
                    .selected_text(bands.clone().nth(self.band).unwrap_or("All bands"))
                    .show_ui(ui, |ui| {
                        for (i, label) in bands.enumerate() {
                            ui.selectable_value(&mut self.band, i, label);
                        }
                    });
                let mut preview = None;
                let mut edit = None;
                let mut star = None;
                egui::ScrollArea::vertical()
                    .id_salt("words")
                    .show(ui, |ui| {
                        for e in &self.rows {
                            if self.band != 0 && self.band != study::band_index(e.rank) + 1 {
                                continue;
                            }
                            let q = self.filter.to_lowercase();
                            if !e.word.contains(&q) && !e.meaning.contains(&q) {
                                continue;
                            }
                            design::surface(ui).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new(&e.word)
                                                    .size(20.)
                                                    .strong()
                                                    .color(
                                                        study::BANDS[study::band_index(e.rank)].1,
                                                    ),
                                            )
                                            .min_size(egui::vec2(100., 40.)),
                                        )
                                        .clicked()
                                    {
                                        preview = Some(e.id.clone());
                                    }
                                    let mut priority = e.priority;
                                    let labels = ["Paused", "Normal", "Priority"];
                                    egui::ComboBox::from_id_salt(("priority", &e.id))
                                        .selected_text(labels[(priority + 1) as usize])
                                        .show_ui(ui, |ui| {
                                            for (v, label) in [-1, 0, 1].into_iter().zip(labels) {
                                                ui.selectable_value(&mut priority, v, label);
                                            }
                                        });
                                    if priority != e.priority {
                                        star = Some((e.id.clone(), priority));
                                    }
                                    if ui
                                        .add_sized([84., 40.], egui::Button::new("Edit"))
                                        .clicked()
                                    {
                                        edit = Some(e.clone());
                                    }
                                });
                                ui.label(&e.meaning);
                                if e.ru.is_empty() {
                                    ui.weak("Needs a sentence");
                                } else if e.reviews == 0 {
                                    ui.weak("New in this direction");
                                } else if let Some(d) = DateTime::from_timestamp(e.due, 0) {
                                    ui.weak(
                                        d.with_timezone(&Local).format("%d.%m %H:%M").to_string(),
                                    );
                                }
                            });
                        }
                    });
                if let Some((id, v)) = star {
                    self.lib.db.execute(
                        "UPDATE cards SET priority=? WHERE id=?",
                        rusqlite::params![v, id],
                    )?;
                    self.reload()?;
                }
                if let Some(id) = preview {
                    self.preview_id = id;
                    self.preview_answer = false;
                    self.page = Page::Preview;
                    self.msg.clear();
                }
                if let Some(e) = edit {
                    self.editor(e)?;
                }
            }
            Page::Preview => {
                if ui.button("Back to My words").clicked() {
                    self.page = Page::Words;
                }
                if let Some(e) = self.rows.iter().find(|e| e.id == self.preview_id) {
                    egui::ScrollArea::vertical()
                        .id_salt(("preview", &e.id))
                        .max_height((ui.available_height() - 62.).max(50.))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            study::card(
                                ui,
                                &self.lib,
                                e,
                                self.preview_answer,
                                false,
                                self.reverse,
                                None,
                            );
                            study::statistics(ui, &self.lib, e);
                        });
                    if ui
                        .add_sized(
                            [ui.available_width(), 52.],
                            egui::Button::new(if self.preview_answer {
                                "Show question"
                            } else {
                                "Show answer"
                            }),
                        )
                        .clicked()
                    {
                        self.preview_answer = !self.preview_answer;
                    }
                }
            }
            Page::Edit => {
                let mut find = false;
                let height = (ui.available_height() - 65.).max(80.);
                egui::ScrollArea::vertical()
                    .id_salt("word-form")
                    .auto_shrink([false, false])
                    .max_height(height)
                    .show(ui, |ui| {
                        design::surface(ui).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let color = study::BANDS[study::band_index(self.edit.rank)].1;
                            ui.label(
                                egui::RichText::new(&self.edit.word)
                                    .strong()
                                    .size(26.)
                                    .color(color),
                            );
                            ui.label(&self.edit.meaning);
                            if !self.edit.context.is_empty() {
                                ui.weak("From your video");
                                study::english(ui, &self.lib, &self.edit.context, 16., None, false);
                            }
                        });
                        design::surface(ui).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                egui::RichText::new("Practice sentence")
                                    .size(19.)
                                    .strong()
                                    .color(design::accent(ui)),
                            );
                            let ru = design::field(ui, "Russian prompt", &mut self.edit.ru);
                            if design::field(ui, "English answer", &mut self.edit.en) || ru {
                                self.edit.credit.clear();
                            }
                            design::field(ui, "Association · this device", &mut self.notes.association);
                            ui.collapsing("Extra example · this device", |ui| {
                                design::field(ui, "Personal example", &mut self.notes.example_en);
                                design::field(ui, "Example translation", &mut self.notes.example_ru);
                            });
                            find = ui
                                .add_sized([182., 44.], egui::Button::new("Find examples"))
                                .clicked();
                            for (en, ru, c, _) in &self.options {
                                if ui
                                    .add_sized(
                                        [ui.available_width(), 44.],
                                        egui::Button::new({
                                            let (mut job, _) = study::english_job(
                                                &self.lib,
                                                en,
                                                None,
                                                16.,
                                                ui.visuals(),
                                            );
                                            job.append(
                                                &format!("\n{ru}"),
                                                0.,
                                                egui::TextFormat::simple(
                                                    egui::FontId::proportional(16.),
                                                    ui.visuals().text_color(),
                                                ),
                                            );
                                            job
                                        })
                                        .wrap(),
                                    )
                                    .clicked()
                                {
                                    self.edit.en = en.clone();
                                    self.edit.ru = ru.clone();
                                    self.edit.credit = c.clone();
                                }
                            }
                        });
                    });
                if find {
                    self.options = self.lib.suggest(
                        &self.edit.word,
                        &self.edit.meaning,
                        &self.edit.context,
                    )?;
                    if self.options.is_empty() {
                        self.msg = "No matching examples. Enter your own sentence.".into();
                    }
                }
                ui.add_space(4.);
                if ui
                    .add_sized([ui.available_width(), 50.], design::primary("Save changes"))
                    .clicked()
                {
                    let tx = self.lib.db.unchecked_transaction()?;
                    let id = self.lib.save_in(&tx, &self.edit)?;
                    problem::save(&tx, &id, &self.notes)?;
                    tx.commit()?;
                    let enriched = self.lib.enrich();
                    self.reload()?;
                    self.page = Page::Words;
                    enriched?;
                    self.msg = "Card saved".into();
                }
            }
        }
        Ok(())
    }
}
impl eframe::App for App {
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if std::env::var_os("VT_SYNC_DISABLED").is_some() {
            return;
        }
        use std::time::{Duration, Instant};
        // An unreachable share must not keep the window open. Sync runs on a
        // worker and is abandoned at the deadline: every local write is one
        // SQLite transaction and an unacknowledged upload is recognised on the
        // next start, so giving up never corrupts the library.
        let deadline = Instant::now() + Duration::from_secs(4);
        let finished = |worker: &std::thread::JoinHandle<Result<bool>>| {
            while !worker.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            worker.is_finished()
        };
        if let Some(worker) = self.syncing.take() {
            if !finished(&worker) {
                eprintln!("Android sync pending: the share did not answer before exit");
                return;
            }
            self.synced_once = matches!(worker.join(), Ok(Ok(_)));
        }
        if self.synced_once && self.sync_changes == self.lib.db.total_changes() {
            return;
        }
        let Ok(root) = data_root().map(|r| r.join("VocabularyTrainer")) else {
            return;
        };
        if !matches!(sync::share(&root), Ok(Some(_))) {
            return;
        }
        let Ok(folder) = sync::folder() else {
            return;
        };
        let worker = std::thread::spawn(move || sync::run(&root, &folder, false));
        if !finished(&worker) {
            eprintln!("Android sync pending: the share did not answer before exit");
        } else if let Ok(Err(e)) = worker.join() {
            eprintln!("Android sync pending: {e:#}");
        }
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.clock.tick(ui.ctx());
        let before = self.page;
        // The Android back button (and the browser-style key) goes back a page.
        if !self.history.is_empty()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::BrowserBack))
        {
            self.go_back();
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(1));
        #[cfg(target_os = "android")]
        let margins = crate::mobile::margins(ui.ctx().pixels_per_point());
        #[cfg(not(target_os = "android"))]
        let margins = 16;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .inner_margin(margins)
                    .fill(ui.visuals().panel_fill),
            )
            .show(ui, |ui| {
                if let Err(err) = self.show(ui) {
                    self.msg = err.to_string();
                    ui.ctx().request_repaint();
                }
            });
        #[cfg(target_os = "android")]
        let pick = word_hover::show_tapped(ui.ctx(), &self.lib);
        #[cfg(not(target_os = "android"))]
        let pick = word_hover::show_pinned(ui.ctx(), &self.lib);
        if let Some(pick) = pick {
            if let Err(err) = self.apply_pick(&pick) {
                self.msg = err.to_string();
            }
            ui.ctx().request_repaint();
        }
        tense_guide::show(ui.ctx());
        if self.page != before && !self.going_back {
            self.history.retain(|p| *p != self.page);
            self.history.push(before);
            if self.history.len() > 30 {
                self.history.remove(0);
            }
        }
        self.going_back = false;
    }
}
#[cfg(not(target_os = "android"))]
fn main() -> Result<()> {
    run_app()
}

fn run_app(#[cfg(target_os = "android")] activity: android_activity::AndroidApp) -> Result<()> {
    let lib = Library::open(&data_root()?.join("VocabularyTrainer"))?;
    #[cfg(not(target_os = "android"))]
    if std::env::args().nth(1).as_deref() == Some("--sync") {
        let changed = sync::run(&data_root()?.join("VocabularyTrainer"), &sync::folder()?, false)?;
        println!("{}", if changed {
            "Sync finished: this library was updated from the share."
        } else {
            "Sync finished: nothing new to exchange (an empty library is published by the first device that has words)."
        });
        return Ok(());
    }
    let mut app = App {
        discovery: Default::default(),
        statistics: Default::default(),
        wordbook: {
            let mut view = wordbook::View::default();
            view.settle();
            view
        },
        coverage: Default::default(),
        clock: Default::default(),
        history: Vec::new(),
        going_back: false,
        reverse: lib.db.query_row(
            "SELECT reverse FROM presentation_settings WHERE id=1",
            [],
            |r| r.get(0),
        )?,
        grammar: Default::default(),
        syncing: None,
        sync_status: String::new(),
        show_sync_result: false,
        undo_grace: std::time::Instant::now(),
        sync_due: std::time::Instant::now(),
        sync_changes: 0,
        synced_once: false,
        sync_share: sync::share(&data_root()?.join("VocabularyTrainer"))
            .ok()
            .flatten()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        tense_stats: None,
        tense_stats_key: None,
        lib,
        rows: vec![],
        page: Page::Study,
        reveal: false,
        hint: false,
        msg: String::new(),
        notes: Default::default(),
        edit: Entry::default(),
        options: vec![],
        lookup: String::new(),
        study_first: false,
        manual_meaning: String::new(),
        manual_en: String::new(),
        manual_ru: String::new(),
        manual_pos: String::new(),
        meanings: vec![],
        filter: String::new(),
        band: 0,
        replay: Default::default(),
        replay_filter: learning::RepeatFilter::All,
        active: String::new(),
        day: library::study_day(Utc::now()),
        limit: 50,
        done: 0,
        new_limit: 50,
        new_done: 0,
        preview_id: String::new(),
        preview_answer: false,
        preview_for: (String::new(), false),
        preview_items: vec![],
        example_alt: HashMap::new(),
        leech: None,
    };
    if let Err(err) = app.lib.refresh_dictionary() {
        app.msg = err.to_string();
    }
    app.reload()?;
    #[cfg(target_os = "android")]
    crate::mobile::schedule_translation()?;
    // Refit the model in the background once enough history accumulated.
    // Shared code path: runs on desktop and on the phone alike.
    std::thread::spawn(|| {
        let root = match data_root().map(|r| r.join("VocabularyTrainer")) {
            Ok(root) => root,
            Err(e) => {
                eprintln!("Optimizer skipped: {e:#}");
                return;
            }
        };
        let db = match rusqlite::Connection::open(root.join("trainer.sqlite3")) {
            Ok(db) => db,
            Err(e) => {
                eprintln!("Optimizer skipped: {e}");
                return;
            }
        };
        let _ = db.busy_timeout(std::time::Duration::from_secs(3));
        match Library::maybe_optimize(&db) {
            Ok(true) => eprintln!("FSRS weights personalized"),
            Ok(false) => {}
            Err(e) => eprintln!("Optimizer skipped: {e:#}"),
        }
    });
    let opts = eframe::NativeOptions {
        #[cfg(target_os = "android")]
        android_app: Some(activity),
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([800., 720.])
            .with_min_inner_size([500., 420.])
            .with_app_id("io.github.dobrianskyi.VocabularyTrainer"),
        ..Default::default()
    };
    eframe::run_native(
        "VocabularyTrainer",
        opts,
        Box::new(move |cc| {
            study::fonts(&cc.egui_ctx);
            design::configure(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
