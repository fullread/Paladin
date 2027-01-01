//! One-time title screen for the native GUI.

use eframe::egui::{self, Align2, Color32, FontId, Rect, TextureHandle, pos2, vec2};

const INK: Color32 = Color32::from_rgb(8, 7, 35);
const IVORY: Color32 = Color32::from_rgb(255, 246, 219);
const GOLD: Color32 = Color32::from_rgb(246, 191, 108);

pub(crate) struct Splash {
    artwork: TextureHandle,
    size_pending: bool,
}

impl Splash {
    pub(crate) fn new(ctx: &egui::Context) -> Self {
        // Keep a copy inside the GUI crate so standalone Cargo packages include it.
        let image = image::load_from_memory_with_format(
            include_bytes!("../../assets/paladin-social.jpg"),
            image::ImageFormat::Jpeg,
        )
        .expect("bundled Paladin artwork must be a valid JPEG")
        .into_rgb8();
        let size = [image.width() as usize, image.height() as usize];
        Self {
            size_pending: true,
            artwork: ctx.load_texture(
                "Paladin splash",
                egui::ColorImage::from_rgb(size, &image),
                egui::TextureOptions::LINEAR,
            ),
        }
    }

    fn size_window(&mut self, ctx: &egui::Context) {
        let (monitor, maximized, fullscreen) = ctx.input(|i| {
            let v = i.viewport();
            (v.monitor_size, v.maximized, v.fullscreen)
        });
        self.size_pending = false;
        if maximized == Some(true) || fullscreen == Some(true) {
            return;
        }
        // Wayland may only report the output after the first buffer is shown.
        // Retry briefly, then leave the size alone even if no output arrives.
        let Some(monitor) = monitor.filter(|size| size.x > 0.0 && size.y > 0.0) else {
            if ctx.cumulative_frame_nr() < 10 {
                self.size_pending = true;
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
            return;
        };
        // The monitor is already in logical points, including fractional scaling.
        // Reserve space for borders, the title bar and the taskbar.
        let size = (monitor - vec2(48.0, 112.0)).clamp(crate::MIN_WINDOW, crate::DEFAULT_WINDOW);
        if (ctx.content_rect().size() - size).length() > 1.0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            let origin = (monitor - size).max(egui::Vec2::ZERO) * 0.5;
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(origin.to_pos2()));
        }
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui) -> bool {
        if self.size_pending {
            self.size_window(ui.ctx());
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(INK))
            .show(ui, |ui| {
                let bounds = ui.max_rect();
                let footer =
                    Rect::from_min_max(pos2(bounds.left(), bounds.bottom() - 38.0), bounds.max);
                let available = Rect::from_min_max(bounds.min, pos2(bounds.right(), footer.top()));
                let pixels = self.artwork.resolution_vec2();
                let scale = (available.width() / pixels.x).min(available.height() / pixels.y);
                let art = Rect::from_center_size(available.center(), pixels * scale);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                let painter = ui.painter();
                painter.image(self.artwork.id(), art, uv, Color32::WHITE);

                painter.hline(
                    footer.x_range(),
                    footer.top(),
                    (1.0, Color32::from_rgb(87, 72, 94)),
                );
                let baseline = footer.center().y;
                painter.text(
                    pos2(footer.left() + 18.0, baseline),
                    Align2::LEFT_CENTER,
                    super::VERSION_LABEL,
                    FontId::monospace(13.0),
                    GOLD,
                );
                painter.text(
                    pos2(footer.right() - 18.0, baseline),
                    Align2::RIGHT_CENTER,
                    "Click or press a key to continue",
                    FontId::monospace(13.0),
                    IVORY,
                );
            });

        let dismissed = ui.input(|i| {
            i.pointer.primary_clicked()
                || i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::Key {
                            pressed: true,
                            repeat: false,
                            ..
                        }
                    )
                })
        });
        if dismissed {
            ui.ctx().request_repaint();
        }
        dismissed
    }
}
