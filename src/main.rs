mod design;
mod discovery;
mod grammar;
mod learning;
mod lexicon;
mod library;
mod study;
mod sync;
mod word_hover;
use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use eframe::egui::{self, Ui};
use library::{Entry, Library, data_root};
#[derive(PartialEq)]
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
}
#[derive(Clone, Copy, PartialEq)]
enum RoundKind {
    Practice,
    New,
    Tomorrow,
    TomorrowPractice,
}
impl RoundKind {
    fn practice(self) -> bool {
        matches!(self, Self::Practice | Self::TomorrowPractice)
    }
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
    Round(RoundKind),
}

struct Round {
    kind: RoundKind,
    cards: Vec<String>,
    position: usize,
}

struct App {
    discovery: discovery::Discovery,
    reverse: bool,
    grammar: grammar::Drill,
    syncing: Option<std::thread::JoinHandle<Result<bool>>>,
    sync_status: String,
    show_sync_result: bool,
    sync_due: std::time::Instant,
    sync_changes: u64,
    synced_once: bool,
    tense_stats: Option<grammar::Statistics>,
    round: Option<Round>,
    lib: Library,
    rows: Vec<Entry>,
    page: Page,
    reveal: bool,
    hint: bool,
    msg: String,
    edit: Entry,
    options: Vec<(String, String, String, bool)>,
    lookup: String,
    meanings: Vec<(String, String, String)>,
    filter: String,
    band: usize,
    active: String,
    day: chrono::NaiveDate,
    limit: u32,
    done: u32,
    new_limit: u32,
    new_done: u32,
    learning: learning::LearningDay,
    preview_id: String,
    preview_answer: bool,
    preview_for: (String, bool),
    preview_items: Vec<(crate::library::Rating, String, String)>,
}
impl App {
    fn start_sync(&mut self) -> Result<()> {
        if std::env::var_os("VT_SYNC_DISABLED").is_some() {
            self.sync_status = "Sync disabled in this session".into();
            return Ok(());
        }
        if self.syncing.is_none() {
            let root = data_root()?.join("VocabularyTrainer");
            self.sync_changes = self.lib.db.total_changes();
            self.sync_status = "Syncing library…".into();
            let folder = sync::folder()?;
            self.syncing = Some(std::thread::spawn(move || sync::run(&root, &folder)));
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
                        #[cfg(target_os = "android")]
                        crate::mobile::schedule_translation()?;
                        self.reload()?;
                    }
                }
                Err(e) => {
                    // A pull can commit before the subsequent upload loses its connection.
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
            if Instant::now() >= self.sync_due {
                self.start_sync()?;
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
            self.round = None;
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
        remap(&mut self.edit.id);
        if let Some(round) = &mut self.round {
            round.cards.iter_mut().for_each(remap);
        }
        if self.page == Page::Discover {
            self.discovery.refresh(&self.lib, self.reverse)?;
        }
        self.rows = rows;
        self.learning = learning::LearningDay::load(&self.lib.db, &self.rows)?;
        (self.limit, self.done) = self.lib.daily_progress()?;
        (self.new_limit, self.new_done) = self.lib.new_progress()?;
        self.day = Local::now().date_naive();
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
    fn add_hovered(&mut self, word: &str, meaning: &str) -> Result<()> {
        let (_, added) = self.lib.add_dictionary_word(word, meaning)?;
        self.reload()?;
        self.msg = if added {
            format!("Added {word} to study")
        } else {
            format!("{word} is already in My words")
        };
        Ok(())
    }
    fn open_add_word(&mut self) {        self.lookup.clear();
        self.meanings.clear();
        self.msg.clear();
        self.page = Page::AddWord;
    }

    fn show_add_word(&mut self, ui: &mut Ui) -> Result<()> {
        let mut selected = None;
        let mut search = false;
        let (used, pending, limit) = self.lib.new_quota()?;
        ui.weak(format!(
            "New today: {used} rated + {pending} waiting · {} left of {limit}",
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
                self.meanings.clear();
                self.msg.clear();
            }
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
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
            match self.meanings.as_slice() {
                [] => self.msg = "Word not found in the offline dictionary. Check the spelling or try its base form.".into(),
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
        if let Some((word, meaning, _)) = selected {
            let (id, added) = self.lib.add_dictionary_word(&word, &meaning)?;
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
    fn editor(&mut self, e: Entry) {
        self.edit = e;
        self.options.clear();
        self.page = Page::Edit;
        self.msg.clear();
    }
    fn start_round(&mut self, kind: RoundKind) -> Result<()> {
        self.reload()?;
        let candidates = self
            .rows
            .iter()
            .filter(|e| e.priority >= 0 && !e.ru.is_empty());
        let planned_today: std::collections::HashSet<String> = if kind == RoundKind::Practice {
            self.lib.db.prepare("SELECT p.card FROM active_round_plan p JOIN study_cards c ON c.id=p.card WHERE p.day=? AND c.reviews>p.initial_reviews")?.query_map([self.day.to_string()],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?
        } else {
            Default::default()
        };
        let cards: Vec<String> = match kind {
            RoundKind::Practice => candidates
                .filter(|e| {
                    planned_today.contains(&e.id)
                        || e.last_review
                            .and_then(|t| DateTime::from_timestamp(t, 0))
                            .is_some_and(|t| t.with_timezone(&Local).date_naive() == self.day)
                })
                .map(|e| e.id.clone())
                .collect(),
            RoundKind::Tomorrow | RoundKind::TomorrowPractice => {
                let mut fresh = self.new_limit.saturating_sub(self.new_done);
                self.lib
                    .planned_round(self.day.succ_opt().unwrap(), kind.practice())?
                    .into_iter()
                    .filter(|(_, new)| {
                        if kind.practice() || !new {
                            true
                        } else if fresh > 0 {
                            fresh -= 1;
                            true
                        } else {
                            false
                        }
                    })
                    .take(if kind.practice() {
                        usize::MAX
                    } else {
                        self.limit.saturating_sub(self.done) as usize
                    })
                    .map(|(id, _)| id)
                    .collect()
            }
            RoundKind::New => {
                let n = 5.min(self.limit.saturating_sub(self.done));
                let mut fresh = self.new_limit.saturating_sub(self.new_done);
                candidates
                    .filter(|e| e.reviews == 0 && e.due <= Utc::now().timestamp())
                    .filter(|e| {
                        if e.other_reviews > 0 {
                            return true;
                        }
                        if fresh == 0 {
                            return false;
                        }
                        fresh -= 1;
                        true
                    })
                    .take(n as usize)
                    .map(|e| e.id.clone())
                    .collect()
            }
        };
        if cards.is_empty() {
            self.msg = match kind {
                RoundKind::Practice => "No rated cards to practise today.",
                RoundKind::New|RoundKind::Tomorrow if self.done >= self.limit => {
                    "Daily review limit reached. You can still practise today's words."
                }
                RoundKind::New if self.new_done >= self.new_limit => {
                    "Daily new-card limit reached. You can still practise today's words."
                }
                RoundKind::Tomorrow => "No cards left to rate in tomorrow’s round within today’s limits. Try Practise tomorrow.",
                RoundKind::TomorrowPractice => "No cards available for tomorrow’s round.",
                RoundKind::New => "No new cards with a practice sentence are available.",
            }
            .into();
        } else {
            self.msg.clear();
            self.round = Some(Round {
                kind,
                cards,
                position: 0,
            });
            self.active.clear();
            self.reveal = false;
            self.hint = false;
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
                "Practice rounds",
                &[
                    ("Practise today", Round(RoundKind::Practice)),
                    ("New round", Round(RoundKind::New)),
                    ("Study tomorrow early", Round(RoundKind::Tomorrow)),
                    ("Practise tomorrow", Round(RoundKind::TomorrowPractice)),
                ],
            ),
            (
                "Library",
                &[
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
                                        Study => self.page == Page::Study && self.round.is_none(),
                                        Discover => self.page == Page::Discover,
                                        Grammar => self.page == Page::Grammar,
                                        Words => self.page == Page::Words,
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
    fn navigation(&mut self, ui: &mut Ui) -> Result<()> {
        use MenuAction::*;
        let mut action = None;
        let compact = ui.available_width() < 480.;
        ui.horizontal(|ui| {
            let title = match self.page {
                Page::Study => match &self.round {
                    None => "Study".to_owned(),
                    Some(round) => {
                        let mode = match round.kind {
                            RoundKind::Practice => "Today · ungraded",
                            RoundKind::New => "New cards · rated",
                            RoundKind::Tomorrow => "Tomorrow · rated early",
                            RoundKind::TomorrowPractice => "Tomorrow · ungraded",
                        };
                        format!(
                            "{mode}   {}/{}",
                            (round.position + 1).min(round.cards.len()),
                            round.cards.len()
                        )
                    }
                },
                Page::Discover => "Discover words".into(),
                Page::Settings => "Settings".into(),
                Page::Grammar => "Speaking drills".into(),
                Page::Words => "My words".into(),
                Page::Stats | Page::TenseStats | Page::DiscoveryStats => "Statistics".into(),
                Page::Edit => "Edit card".into(),
                Page::AddWord => "Add word".into(),
                Page::Preview => "Card preview".into(),
            };
            let title = egui::RichText::new(title)
                .size(if compact { 22. } else { 25. })
                .strong();
            if compact {
                let width = (ui.available_width() - 120.).max(32.);
                ui.add_sized(
                    [width, 46.],
                    egui::Label::new(title).wrap().halign(egui::Align::Min),
                );
            } else {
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
                if !compact && self.page == Page::Grammar && ui.button("Tense stats").clicked() {
                    self.page = Page::TenseStats;
                }
            });
        });
        if let Some(command) = action {
            self.msg.clear();
            match command {
                Study => {
                    if self.round.take().is_some() {
                        self.active.clear();
                    }
                    self.page = Page::Study;
                }
                Discover => {
                    self.discovery.refresh(&self.lib, self.reverse)?;
                    self.page = Page::Discover;
                }
                Settings => self.page = Page::Settings,
                Grammar => self.page = Page::Grammar,
                Words => self.page = Page::Words,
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
                    self.start_sync()?;
                    self.msg = self.sync_status.clone();
                    self.show_sync_result = true;
                }
                Round(kind) => {
                    self.page = Page::Study;
                    self.start_round(kind)?;
                }
            }
        }
        Ok(())
    }
    fn study_limits(&mut self, ui: &mut Ui) -> Result<()> {
        let mut goal = self.learning.goal as u32;
        design::study_number(ui, "Daily recall goal", &mut goal, 1..=50);
        if goal as usize != self.learning.goal {
            self.lib
                .db
                .execute("UPDATE study_settings SET recall_goal=? WHERE id=1", [goal])?;
            self.learning.goal = goal as usize;
        }
        let mut limit = self.limit;
        design::study_number(ui, "Daily review limit", &mut limit, 1..=100);
        if limit != self.limit {
            self.lib.db.execute(
                "UPDATE study_settings SET daily_limit=? WHERE id=1",
                [limit],
            )?;
            self.limit = limit;
        }
        let mut new_limit = self.new_limit;
        design::study_number(ui, "New cards per day", &mut new_limit, 0..=100);
        if new_limit != self.new_limit {
            self.lib.db.execute(
                "UPDATE study_settings SET new_limit=? WHERE id=1",
                [new_limit],
            )?;
            self.new_limit = new_limit;
        }
        if self.limit < 5 * self.new_limit {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Review limit is below 5× new cards: the queue will grow. Usually 150–200 reviews go with 10–15 new.",
            );
        }
        Ok(())
    }
    fn word_statistics(&mut self, ui: &mut Ui) -> Result<()> {
        ui.heading(if self.reverse {
            "English to Russian"
        } else {
            "Russian to English"
        });
        if let Some(retention) = self.lib.retention_30d()? {
            ui.label(format!(
                "True retention over 30 days: {:.0}% (goal ~90%)",
                retention * 100.
            ));
        } else {
            ui.label("True retention over 30 days: no reviews yet");
        }
        ui.label(format!(
            "Due soon: {} in 7 days · {} in 30 days",
            self.lib.due_forecast(7)?,
            self.lib.due_forecast(30)?
        ));
        let leeches = self.lib.leeches(5)?;
        if !leeches.is_empty() {
            let list = leeches
                .iter()
                .map(|(w, _, fails)| format!("{w} ({fails})"))
                .collect::<Vec<_>>()
                .join(", ");
            ui.label(format!("Stuck words (4+ fails): {list}"));
        }
        ui.weak(format!(
            "Recalled after a miss: {} / {} words",
            self.learning.recovered.len(),
            self.learning.goal
        ))
        .on_hover_text("A word counts once when you recall it after missing it.");
        ui.label(format!(
            "Easy on first show (long interval, risky): {}   ·   Recalled on a later day: {}",
            self.learning.known.len(),
            self.learning.later.len()
        ));

        ui.label(format!(
            "New words missed today: {} / 2",
            self.learning.unfamiliar_today
        ));
        ui.label(format!(
            "Reviews today (both directions): {} of {}",
            self.done, self.limit
        ));
        self.study_limits(ui)?;
        ui.weak(format!("{} new cards introduced today", self.new_done));
        let total: i64 = self.rows.iter().map(|e| e.reviews).sum();
        let other: i64 = self.rows.iter().map(|e| e.other_reviews).sum();
        let (production, recognition) = if self.reverse {
            (other, total)
        } else {
            (total, other)
        };
        ui.label(format!("Lifetime reviews · Russian to English: {production} · English to Russian: {recognition}"));
        ui.add_space(16.);
        ui.heading("Saved cards by frequency");
        if let Some(band) = self.learning.next_band {
            let (label, color) = study::BANDS[band];
            ui.colored_label(color, format!("Current frequency band: {label}"));
        }
        ui.weak("Confirmed = recalled on two separate days since the last miss.");

        egui::Grid::new("frequency-progress")
            .striped(true)
            .spacing([18., 8.])
            .show(ui, |ui| {
                for h in [
                    "Band",
                    "Saved",
                    "Started",
                    "Confirmed",
                    "Priority",
                    "Paused",
                ] {
                    ui.strong(h);
                }
                ui.end_row();
                for (band, (label, color)) in study::BANDS.into_iter().enumerate() {
                    let entries = self
                        .rows
                        .iter()
                        .filter(|e| study::band_index(e.rank) == band);
                    ui.colored_label(color, label);
                    for value in [
                        entries.clone().count(),
                        entries.clone().filter(|e| e.reviews > 0).count(),
                        entries
                            .clone()
                            .filter(|e| self.learning.confirmed.contains(&e.id))
                            .count(),
                        entries.clone().filter(|e| e.priority == 1).count(),
                        entries.filter(|e| e.priority < 0).count(),
                    ] {
                        ui.label(value.to_string());
                    }
                    ui.end_row();
                }
            });
        Ok(())
    }
    fn show(&mut self, ui: &mut Ui) -> Result<()> {
        if self.day != Local::now().date_naive() {
            self.round = None;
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
        self.poll_sync()?;
        self.navigation(ui)?;
        ui.separator();
        if !self.msg.is_empty() {
            ui.label(&self.msg);
        }
        ui.add_space(12.);
        if self.page != Page::Study {
            self.round = None;
            self.active.clear();
        }
        if matches!(
            self.page,
            Page::Stats | Page::TenseStats | Page::DiscoveryStats
        ) {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.page, Page::Stats, "Vocabulary");
                ui.selectable_value(&mut self.page, Page::TenseStats, "Tenses");
                ui.selectable_value(&mut self.page, Page::DiscoveryStats, "Discovery");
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
                let practice = self.round.as_ref().is_some_and(|r| r.kind.practice());
                let now = Utc::now().timestamp();
                let due = self.learning.queue(
                    &self.rows,
                    now,
                    self.limit.saturating_sub(self.done) as usize,
                    self.new_limit.saturating_sub(self.new_done) as usize,
                    self.done,
                );
                ui.label(format!(
                    "Recalled after a miss: {} / {} words   ·   Reviews: {} / {}",
                    self.learning.recovered.len(),
                    self.learning.goal,
                    self.done,
                    self.limit
                ));
                // Finish the visible card when another word becomes due during an answer.
                let selected = if let Some(round) = &self.round {
                    round.cards.get(round.position).and_then(|id| {
                        self.rows.iter().find(|e| {
                            &e.id == id
                                && e.priority >= 0
                                && (practice
                                    || (self.done < self.limit
                                        && (e.reviews == 0
                                            && (self.new_done < self.new_limit
                                                || e.other_reviews > 0)
                                            || round.kind == RoundKind::Tomorrow && e.reviews > 0)))
                        })
                    })
                } else {
                    due.iter()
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
                        .or_else(|| due.first().copied())
                };
                if let Some(mut e) = selected.cloned() {
                    if self.active != e.id {
                        if !practice {
                            e.views = self.lib.record_view(&e.id, e.reverse)?;
                        }
                        if let Some(row) = self.rows.iter_mut().find(|row| row.id == e.id) {
                            row.views = e.views;
                        }
                        self.active = e.id.clone();
                        self.reveal = false;
                        self.hint = false;
                    }
                    if self.preview_for != (e.id.clone(), self.hint) {
                        self.preview_for = (e.id.clone(), self.hint);
                        let hinted = self.hint;
                        self.preview_items = match self.lib.rating_preview(&e, hinted) {
                            Ok((step, rows)) => rows
                                .into_iter()
                                .filter(|(r, _)| {
                                    !matches!(r, crate::library::Rating::Easy)
                                        || (step >= 2 && !hinted)
                                })
                                .map(|(r, secs)| {
                                    (
                                        r,
                                        design::interval_text(secs),
                                        design::rating_anchor(r).to_owned(),
                                    )
                                })
                                .collect(),
                            Err(_) => vec![],
                        };
                    }
                    let height = (ui.available_height() - 80.).max(50.);
                    egui::ScrollArea::vertical()
                        .id_salt(("card", &e.id))
                        .auto_shrink([false, false])
                        .max_height(height)
                        .show(ui, |ui| {
                            study::card(ui, &self.lib, &e, self.reveal, self.hint, self.reverse);
                            study::statistics(ui, &e);
                        });
                    ui.add_space(6.);
                    ui.separator();
                    let mut grade = None;
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(6, 4))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 12.;
                            let button = |ui: &mut Ui, label: &str| {
                                ui.add_sized(
                                    [ui.available_width(), 52.],
                                    egui::Button::new(egui::RichText::new(label).size(19.)),
                                )
                                .clicked()
                            };
                            if self.reveal && practice {
                                if button(ui, "Next card") {
                                    if let Some(round) = &mut self.round {
                                        round.position += 1;
                                    }
                                    self.active.clear();
                                    self.reveal = false;
                                    self.hint = false;
                                }
                            } else if self.reveal {
                                if self.preview_items.is_empty() {
                                    grade = design::rating_buttons(ui);
                                } else {
                                    grade = design::rating_buttons_intervals(ui, &self.preview_items);
                                }
                                ui.weak("Again — не вспомнил, вернётся сегодня · с подсказкой засчитывается как Hard.");
                            } else {
                                ui.columns(2, |cols| {
                                    let w = cols[0].available_width();
                                    if cols[0]
                                        .add_sized([w, 52.], design::primary("Show answer"))
                                        .clicked()
                                    {
                                        self.reveal = true;
                                    }
                                    if button(&mut cols[1], "Hint") {
                                        self.hint = true;
                                    }
                                });
                            }
                        });
                    if let Some(r) = grade {
                        self.lib.grade(&e, r, self.hint)?;
                        if let Some(round) = &mut self.round {
                            round.position += 1;
                        }
                        self.active.clear();
                        self.reload()?;
                        self.reveal = false;
                        self.hint = false;
                    }
                } else {
                    self.active.clear();
                    if self.round.is_some() {
                        ui.heading("Round complete");
                    } else {
                        ui.heading(if self.done >= self.limit {
                            "Daily session complete"
                        } else if self.learning.recovered.len() >= self.learning.goal {
                            "Daily recall goal reached"
                        } else if self.learning.pending > 0 {
                            "Waiting for the next spaced review"
                        } else if self.new_done >= self.new_limit
                            && self.rows.iter().any(|e| {
                                e.reviews == 0
                                    && e.priority >= 0
                                    && !e.ru.is_empty()
                                    && e.due <= now
                            })
                        {
                            "Daily new-card limit reached"
                        } else if self.rows.is_empty() {
                            "No cards yet"
                        } else {
                            "All caught up"
                        });
                    }
                    if due.is_empty()
                        && let Some(t) = self
                            .rows
                            .iter()
                            .filter(|e| {
                                e.priority >= 0
                                    && e.due > now
                                    && self.done < self.limit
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
                    if self.round.is_some()
                        && scheduled > 0
                        && action(
                            ui,
                            &format!("Continue scheduled study ({scheduled} available)"),
                        )
                    {
                        self.round = None;
                    }
                    if self.done < self.limit
                        && self.rows.iter().any(|e| {
                            e.priority >= 0
                                && !e.ru.is_empty()
                                && e.due <= now
                                && e.reviews == 0
                                && (e.other_reviews > 0 || self.new_done < self.new_limit)
                        })
                        && action(ui, "Start another new-card round")
                    {
                        self.start_round(RoundKind::New)?;
                    }
                    if self.rows.iter().any(|e| {
                        e.priority >= 0
                            && !e.ru.is_empty()
                            && e.last_review
                                .and_then(|t| DateTime::from_timestamp(t, 0))
                                .is_some_and(|t| t.with_timezone(&Local).date_naive() == self.day)
                    }) && action(ui, "Practise today’s words (ungraded)")
                    {
                        self.start_round(RoundKind::Practice)?;
                    }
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
                if self.tense_stats.is_none() {
                    self.tense_stats = Some(grammar::Statistics::load(&self.lib.db)?);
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
                        Ok(())
                    })
                    .inner?;
            }
            Page::Discover => {
                let (used, pending, limit) = self.lib.new_quota()?;
                ui.weak(format!(
                    "New today: {used} rated + {pending} waiting · {} left of {limit}",
                    limit.saturating_sub(used + pending)
                ));
                if self.discovery.show(ui, &self.lib)? {
                    self.reload()?;
                }
            }
            Page::DiscoveryStats => discovery::statistics(ui, &self.lib)?,
            Page::Grammar => self.grammar.show(ui, &self.lib, self.reverse)?,
            Page::AddWord => self.show_add_word(ui)?,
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
                    self.editor(e);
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
                            study::card(ui, &self.lib, e, self.preview_answer, false, self.reverse);
                            study::statistics(ui, e);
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
                    self.lib.save(&self.edit)?;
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
        if let Some(worker) = self.syncing.take() {
            self.synced_once = matches!(worker.join(), Ok(Ok(_)));
        }
        if (!self.synced_once || self.sync_changes != self.lib.db.total_changes())
            && let Ok(root) = data_root()
            && let Ok(folder) = sync::folder()
            && let Err(e) = sync::run(&root.join("VocabularyTrainer"), &folder)
        {
            eprintln!("Android sync pending: {e:#}");
        }
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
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
        if let Some((word, meaning)) = word_hover::show_tapped(ui.ctx(), &self.lib) {
            if let Err(err) = self.add_hovered(&word, &meaning) {
                self.msg = err.to_string();
            }
            ui.ctx().request_repaint();
        }
        #[cfg(not(target_os = "android"))]
        if let Some((word, meaning)) = word_hover::show_pinned(ui.ctx(), &self.lib) {
            if let Err(err) = self.add_hovered(&word, &meaning) {
                self.msg = err.to_string();
            }
            ui.ctx().request_repaint();
        }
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
        sync::run(&data_root()?.join("VocabularyTrainer"), &sync::folder()?)?;
        println!("Synced with Android.");
        return Ok(());
    }
    let mut app = App {
        discovery: Default::default(),
        reverse: lib.db.query_row(
            "SELECT reverse FROM presentation_settings WHERE id=1",
            [],
            |r| r.get(0),
        )?,
        grammar: Default::default(),
        syncing: None,
        sync_status: String::new(),
        show_sync_result: false,
        sync_due: std::time::Instant::now(),
        sync_changes: 0,
        synced_once: false,
        tense_stats: None,
        round: None,
        lib,
        rows: vec![],
        page: Page::Study,
        reveal: false,
        hint: false,
        msg: String::new(),
        edit: Entry::default(),
        options: vec![],
        lookup: String::new(),
        meanings: vec![],
        filter: String::new(),
        band: 0,
        active: String::new(),
        day: Local::now().date_naive(),
        limit: 50,
        done: 0,
        new_limit: 50,
        learning: Default::default(),
        new_done: 0,
        preview_id: String::new(),
        preview_answer: false,
        preview_for: (String::new(), false),
        preview_items: vec![],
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
