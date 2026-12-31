//! Byte-range fields shared by preview, export, and conversion.

use eframe::egui;

fn byte_count(text: &str, default: u64, field: &str) -> Result<u64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(default);
    }
    text.parse()
        .map_err(|_| format!("{field} must be a whole number from 0 to {}.", u64::MAX))
}

pub(crate) struct RangeInput {
    pub range: Result<(u64, u64), String>,
    pub has_focus: bool,
}

pub(crate) fn parse_range(skip: &str, keep: &str) -> Result<(u64, u64), String> {
    Ok((
        byte_count(skip, 0, "Skip bytes")?,
        byte_count(keep, u64::MAX, "Keep bytes")?,
    ))
}

pub(crate) fn fields(
    ui: &mut egui::Ui,
    skip: &mut String,
    keep: &mut String,
    error: &mut Option<String>,
    keep_hint: &str,
) -> RangeInput {
    let mut has_focus = false;
    egui::Grid::new("byte_range").num_columns(2).show(ui, |ui| {
        for (label, field, hint) in [
            ("Skip bytes", &mut *skip, "0"),
            ("Keep bytes", &mut *keep, keep_hint),
        ] {
            let label = ui.label(label);
            let input = egui::TextEdit::singleline(field)
                .hint_text(hint)
                .desired_width(190.0);
            let response = ui.add(input).labelled_by(label.id);
            has_focus |= response.has_focus();
            if response.changed() {
                *error = None;
            }
            ui.end_row();
        }
    });
    RangeInput {
        range: parse_range(skip, keep),
        has_focus,
    }
}
