//! Search the mounted volume on an independent read-only handle.

use std::fs::File;
use std::sync::{Arc, mpsc};

use eframe::egui;
use paladin_core::RedSeaImage;
use paladin_core::search::{SearchHit, find_names_while};

use crate::state::{BreadcrumbEntry, MountedVolume, PendingAction};

enum FindAction {
    None,
    Close,
    Search,
    Open(SearchHit),
}

enum Results {
    Idle,
    Searching {
        receiver: mpsc::Receiver<Result<Vec<SearchHit>, String>>,
        // Dropping or replacing the form cancels the worker through its Weak reference.
        _lifetime: Arc<()>,
    },
    Ready(Vec<SearchHit>),
}

pub(crate) struct FindWindow {
    pattern: String,
    scope: String,
    ignore_case: bool,
    focus_pattern: bool,
    results: Results,
    revision: Option<u64>,
    selected: Option<usize>,
    error: Option<String>,
}

impl Default for FindWindow {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            scope: "/".into(),
            ignore_case: false,
            focus_pattern: true,
            results: Results::Idle,
            revision: None,
            selected: None,
            error: None,
        }
    }
}

impl FindWindow {
    fn set_error(&mut self, message: String) {
        self.error = Some(message);
    }

    fn clear_results(&mut self) {
        self.results = Results::Idle;
        self.revision = None;
        self.selected = None;
        self.error = None;
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        reader: paladin_core::Result<RedSeaImage<File>>,
        revision: u64,
    ) {
        self.clear_results();
        if !self.scope.starts_with('/') {
            self.set_error("Enter an absolute folder path, such as / or /Home.".into());
            return;
        }
        let mut reader = match reader {
            Ok(reader) => reader,
            Err(error) => {
                self.set_error(error.to_string());
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        let lifetime = Arc::new(());
        let active = Arc::downgrade(&lifetime);
        let pattern = self.pattern.clone();
        let scope = self.scope.clone();
        let ignore_case = self.ignore_case;
        let repaint = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("find-in-volume".into())
            .spawn(move || {
                let hits =
                    find_names_while(&mut reader, &scope, pattern.as_bytes(), ignore_case, || {
                        active.strong_count() != 0
                    });
                drop(reader);
                if sender.send(hits.map_err(|err| err.to_string())).is_ok() {
                    repaint.request_repaint();
                }
            });
        match worker {
            Ok(_) => {
                self.revision = Some(revision);
                self.results = Results::Searching {
                    receiver,
                    _lifetime: lifetime,
                };
            }
            Err(error) => self.set_error(error.to_string()),
        }
        ctx.request_repaint();
    }

    fn poll(&mut self, revision: u64) {
        if self.revision.is_some_and(|searched| searched != revision) {
            self.clear_results();
            self.set_error("The volume changed. Search again for current results.".into());
            return;
        }
        let Results::Searching { receiver, .. } = &self.results else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("The search stopped unexpectedly.".into()),
        };
        match result {
            Ok(hits) => self.results = Results::Ready(hits),
            Err(message) => {
                self.clear_results();
                self.set_error(message);
            }
        }
    }

    fn show(&mut self, ctx: &egui::Context, revision: u64) -> FindAction {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            return FindAction::Close;
        }
        self.poll(revision);
        let mut action = FindAction::None;
        let mut submit = false;
        egui::Modal::new(egui::Id::unique("find_in_volume")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 32.0).clamp(1.0, 530.0));
            ui.heading("Find in Volume");
            let pattern_id = egui::Id::unique("find_volume_pattern");
            let scope_id = egui::Id::unique("find_volume_scope");
            // The initial sizing pass renders disabled widgets, which surrender focus.
            if self.focus_pattern && !ui.is_sizing_pass() {
                self.focus_pattern = false;
                ui.memory_mut(|m| m.request_focus(pattern_id));
            }
            let enter = ui.memory(|m| m.has_focus(pattern_id) || m.has_focus(scope_id))
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
            let pattern_label = ui.label("Filename pattern");
            let pattern = ui
                .add(
                    egui::TextEdit::singleline(&mut self.pattern)
                        .id(pattern_id)
                        .hint_text("*.HC.Z")
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(pattern_label.id)
                .on_hover_text(
                    "Match the whole filename. Use * for any number of bytes and ? for one byte.",
                );
            let scope_label = ui.label("Folder scope");
            let scope = ui
                .add(
                    egui::TextEdit::singleline(&mut self.scope)
                        .id(scope_id)
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(scope_label.id)
                .on_hover_text(
                    "Search this folder and its descendants. Use / for the entire volume.",
                );
            let ignore_case = ui
                .checkbox(&mut self.ignore_case, "Ignore case")
                .on_hover_text("Match ASCII letters regardless of case.");
            if pattern.changed() || scope.changed() || ignore_case.changed() {
                self.clear_results();
            }
            ui.horizontal(|ui| {
                let enabled =
                    !self.pattern.is_empty() && !matches!(self.results, Results::Searching { .. });
                submit = ui
                    .add_enabled(enabled, egui::Button::new("Search"))
                    .clicked()
                    || (enabled && enter);
                if ui.button("Close").clicked() {
                    action = FindAction::Close;
                }
            });
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            match &self.results {
                Results::Idle => {}
                Results::Searching { .. } => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Searching…");
                    });
                }
                Results::Ready(hits) => {
                    ui.separator();
                    match hits.len() {
                        0 => ui.label("No matches"),
                        1 => ui.label("1 match"),
                        n => ui.label(format!("{n} matches")),
                    };
                    if !hits.is_empty() {
                        let row_height = ui.spacing().interact_size.y;
                        let height = (ctx.content_rect().height() - 240.0).clamp(72.0, 240.0);
                        egui::ScrollArea::both().max_height(height).show_rows(
                            ui,
                            row_height,
                            hits.len(),
                            |ui, rows| {
                                for index in rows {
                                    let hit = &hits[index];
                                    let icon = if hit.entry.attr.is_dir() {
                                        egui_phosphor::regular::FOLDER
                                    } else {
                                        egui_phosphor::regular::FILE
                                    };
                                    let label =
                                        format!("{icon}  {}", String::from_utf8_lossy(&hit.path));
                                    let selected = self.selected == Some(index);
                                    let row = ui.selectable_label(selected, label).on_hover_text(
                                        "Double-click to open in the containing folder",
                                    );
                                    if row.clicked() {
                                        self.selected = Some(index);
                                    }
                                    if selected && row.double_clicked() {
                                        action = FindAction::Open(hit.clone());
                                    }
                                }
                            },
                        );
                    }
                }
            }
        });
        if submit && matches!(action, FindAction::None) {
            return FindAction::Search;
        }
        action
    }
}

/// Resolve the raw path on the current mount before changing navigation.
fn open_find_result(
    mv: &mut MountedVolume,
    hit: &paladin_core::search::SearchHit,
) -> Result<(), String> {
    let changed = || "This entry changed. Search again to locate it.".to_owned();
    let separator = hit
        .path
        .iter()
        .rposition(|&b| b == b'/')
        .ok_or_else(changed)?;
    let mut stable = if mv.read_only {
        Some(mv.inspection_reader().map_err(|e| e.to_string())?)
    } else {
        None
    };
    let image = stable.as_mut().unwrap_or(&mut mv.img);
    let folders = paladin_core::search::resolve_folder(image, &hit.path[..=separator])
        .map_err(|e| e.to_string())?;
    let root = image.boot().root_clus;
    let parent = folders.last().map_or(root, |entry| entry.clus);
    if parent != hit.parent_clus {
        return Err(changed());
    }
    let entries = image.read_dir(parent).map_err(|e| e.to_string())?;
    let (live_index, (slot, entry)) = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.attr.is_deleted())
        .enumerate()
        .find(|(_, (_, entry))| **entry == hit.entry)
        .ok_or_else(changed)?;
    let is_dir = entry.attr.is_dir();
    let preview = if is_dir {
        None
    } else {
        Some(crate::panels::preview::read_preview(image, entry).map_err(|e| e.to_string())?)
    };

    if let Some(fresh) = &stable
        && fresh.boot() != mv.img.boot()
    {
        // Keep browsing on an ordinary handle. The stable handle protects the
        // remount and the path resolution above, then releases its read lock.
        mv.img = fresh
            .reopen_for_inspection(&mv.path)
            .map_err(|e| e.to_string())?;
        mv.space = None;
    }
    mv.current_dir_clus = parent;
    mv.breadcrumbs = vec![BreadcrumbEntry {
        name: "/".to_owned(),
        clus: root,
    }];
    mv.breadcrumbs
        .extend(folders.into_iter().map(|folder| BreadcrumbEntry {
            name: folder.name_str().into_owned(),
            clus: folder.clus,
        }));
    mv.select_live(slot, entry);
    mv.preview = preview;
    mv.preview_error = None;
    mv.reveal_listing_row = Some(if mv.show_deleted { slot } else { live_index });
    Ok(())
}

pub(super) fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let Some(PendingAction::Find(window)) = &mut mv.pending else {
        return;
    };
    match window.show(ctx, mv.img.revision()) {
        FindAction::None => {}
        FindAction::Search => {
            let reader = mv.inspection_reader();
            if let Some(PendingAction::Find(window)) = &mut mv.pending {
                window.start(ctx, reader, mv.img.revision());
            }
        }
        FindAction::Close => mv.pending = None,
        FindAction::Open(hit) => match open_find_result(mv, &hit) {
            Ok(()) => mv.pending = None,
            Err(error) => {
                if let Some(PendingAction::Find(window)) = &mut mv.pending {
                    window.set_error(error);
                }
            }
        },
    }
}
