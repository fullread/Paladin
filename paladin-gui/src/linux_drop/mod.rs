//! Supply the host drag events missing from winit's Linux backends.
//! All file handling stays in the same import path as Windows and the picker.

mod uri;
mod wayland;
mod x11;

use crate::PaladinApp;
use crate::state::{AppState, MountedVolume, PendingAction};
use eframe::egui;

pub(super) struct Desktop {
    app: PaladinApp,
    x11: Option<x11::X11>,
    wayland: Option<wayland::Wayland>,
}

impl Desktop {
    pub(super) fn new(app: PaladinApp, cc: &eframe::CreationContext<'_>) -> Self {
        let window = cc.winit_window();
        Self {
            app,
            x11: window.and_then(|w| x11::X11::new(w)),
            wayland: window.and_then(|w| wayland::Wayland::new(w, &cc.egui_ctx)),
        }
    }
}

fn writable(state: &mut AppState) -> Option<&mut MountedVolume> {
    match state {
        AppState::Mounted(mv) if !mv.read_only && mv.pending.is_none() => Some(mv),
        _ => None,
    }
}

fn target_key(mv: &MountedVolume) -> egui::Id {
    egui::Id::unique((
        &mv.path,
        mv.volume_byte_offset,
        mv.current_dir_clus,
        mv.img.revision(),
    ))
}

impl eframe::App for Desktop {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let target = writable(&mut self.app.state);
        if let Some(x11) = &mut self.x11
            && target.is_some()
        {
            x11.update(ctx, input);
        }
        if let Some(wayland) = &mut self.wayland {
            wayland.update(ctx, input, target.as_deref().map(target_key));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
        if let Some(wayland) = &mut self.wayland
            && let Some(mv) = writable(&mut self.app.state)
            && let Err(error) = wayland.complete_drop(ui.ctx(), mv)
        {
            mv.pending = Some(PendingAction::ConversionError {
                title: "Could not import dropped files",
                message: error.to_string(),
            });
        }
    }
}
