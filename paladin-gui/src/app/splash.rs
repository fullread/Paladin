//! One-time title screen for the native GUI.

use eframe::egui::{self, Align2, Color32, FontId, Rect, TextureHandle, pos2, vec2};

const INK: Color32 = Color32::from_rgb(8, 7, 35);
const IVORY: Color32 = Color32::from_rgb(255, 246, 219);
const GOLD: Color32 = Color32::from_rgb(246, 191, 108);

pub(crate) struct Splash {
    landscape: TextureHandle,
    title: TextureHandle,
}

impl Splash {
    pub(crate) fn new(ctx: &egui::Context) -> Self {
        let landscape =
            egui_extras::image::load_image_bytes(include_bytes!("../../assets/redsea-splash.png"))
                .expect("bundled RedSea splash must be a valid PNG");
        Self {
            landscape: ctx.load_texture(
                "RedSea at startup",
                landscape,
                egui::TextureOptions::NEAREST,
            ),
            title: ctx.load_texture(
                "Paladin title",
                title_bitmap(),
                egui::TextureOptions::NEAREST,
            ),
        }
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui) -> bool {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(INK))
            .show(ui, |ui| {
                let bounds = ui.max_rect();
                let footer =
                    Rect::from_min_max(pos2(bounds.left(), bounds.bottom() - 38.0), bounds.max);
                let available = Rect::from_min_max(bounds.min, pos2(bounds.right(), footer.top()));
                let pixels = self.landscape.resolution_vec2();
                let scale = (available.width() / pixels.x).min(available.height() / pixels.y);
                let art = Rect::from_center_size(available.center(), pixels * scale);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                let painter = ui.painter();
                painter.image(self.landscape.id(), art, uv, Color32::WHITE);

                // Integer-sized physical pixels keep the 8×8 lettering sharp at any DPI.
                let dpi = ui.ctx().pixels_per_point();
                let cell = (art.width() * 0.008 * dpi).round().max(1.0) / dpi;
                let origin = art.min + vec2(art.width() * 0.067, art.height() * 0.21);
                let title = Rect::from_min_size(origin, self.title.resolution_vec2() * cell);
                painter.image(self.title.id(), title, uv, IVORY);
                let subtitle_size = (art.width() * 0.021).clamp(14.0, 26.0);
                painter.text(
                    title.left_bottom() + vec2(cell, cell),
                    Align2::LEFT_TOP,
                    "RedSea filesystem browser",
                    FontId::monospace(subtitle_size),
                    GOLD,
                );

                painter.hline(
                    footer.x_range(),
                    footer.top(),
                    (1.0, Color32::from_rgb(87, 72, 94)),
                );
                let baseline = footer.center().y;
                painter.text(
                    pos2(footer.left() + 18.0, baseline),
                    Align2::LEFT_CENTER,
                    super::version_label(),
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

/// PALADIN in the 8×8 system font from TempleOS Kernel/FontStd.HC.
fn title_bitmap() -> egui::ColorImage {
    const A: u64 = 0x006666667E66663C;
    let glyphs: [u64; 7] = [
        0x000606063E66663E,
        A,
        0x007E060606060606,
        A,
        0x001E36666666361E,
        0x007E18181818187E,
        0x006666767E6E6666,
    ];
    let mut bitmap = egui::ColorImage::filled([glyphs.len() * 8, 8], Color32::TRANSPARENT);
    for (i, glyph) in glyphs.iter().enumerate() {
        for (y, row) in glyph.to_le_bytes().into_iter().enumerate() {
            for x in 0..8 {
                if row & (1 << x) != 0 {
                    bitmap[(i * 8 + x, y)] = Color32::WHITE;
                }
            }
        }
    }
    bitmap
}
