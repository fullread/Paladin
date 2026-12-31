//! Read the text portion of a DolDoc. Native files may append binary resources
//! after the first NUL (TempleOS Adam/DolDoc/DocFile.HC).

use std::ops::Range;

use eframe::egui::{self, Color32};
use paladin_core::compression::{unz_filename, z_filename};

use crate::state::{BreadcrumbEntry, MountedVolume};

mod destination;
pub(super) use destination::LocalLink;

const COLORS: [&str; 16] = [
    "BLACK", "BLUE", "GREEN", "CYAN", "RED", "PURPLE", "BROWN", "LTGRAY", "DKGRAY", "LTBLUE",
    "LTGREEN", "LTCYAN", "LTRED", "LTPURPLE", "YELLOW", "WHITE",
];
const PALETTE: [[u8; 3]; 16] = [
    [0, 0, 0],
    [0, 0, 170],
    [0, 128, 0],
    [0, 128, 128],
    [170, 0, 0],
    [128, 0, 128],
    [170, 85, 0],
    [170, 170, 170],
    [85, 85, 85],
    [85, 85, 255],
    [85, 255, 85],
    [85, 255, 255],
    [255, 85, 85],
    [255, 85, 255],
    [255, 255, 85],
    [255, 255, 255],
];
// The printable upper half of the standard TempleOS 8-bit PC character set.
const EXTENDED: &str = concat!(
    "ÇüéâäàåçêëèïîìÄÅ",
    "ÉæÆôöòûùÿÖÜ¢£¥₧ƒ",
    "áíóúñÑªº¿⌐¬½¼¡«»",
    "░▒▓│┤╡╢╖╕╣║╗╝╜╛┐",
    "└┴┬├─┼╞╟╚╔╩╦╠═╬╧",
    "╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀",
    "αßΓπΣσµτΦΘΩδ∞φε∩",
    "≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}"
);

pub(super) fn decode(bytes: &[u8]) -> String {
    static EXTENDED_CHARS: std::sync::LazyLock<Vec<char>> =
        std::sync::LazyLock::new(|| EXTENDED.chars().collect());
    let mut text = String::with_capacity(bytes.len());
    let mut src = bytes.iter().copied().peekable();
    while let Some(b) = src.next() {
        match b {
            b'\r' => {
                src.next_if_eq(&b'\n');
                text.push('\n');
            }
            b'\t' => text.push_str("    "),
            0x1f => text.push('\u{a0}'), // native shift-space
            b'\n' | 0x20..=0x7e => text.push(char::from(b)),
            0x80..=0xff => text.push(EXTENDED_CHARS[usize::from(b - 0x80)]),
            _ => {} // includes the saved editor cursor, byte 5
        }
    }
    text
}

fn color_number(s: &str) -> Option<u8> {
    s.parse::<u8>().ok().filter(|&n| n < 16).or_else(|| {
        COLORS
            .iter()
            .position(|&name| name.eq_ignore_ascii_case(s))
            .map(|n| n as u8)
    })
}

fn color(index: u8) -> Color32 {
    let [r, g, b] = PALETTE[usize::from(index)];
    Color32::from_rgb(r, g, b)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    fg: Option<u8>,
    bg: Option<u8>,
    underline: bool,
    heading: bool,
    centered: bool,
}

struct Span {
    text: String,
    style: Style,
    link: Option<LocalLink>,
}

struct Piece {
    span: usize,
    bytes: Range<usize>,
}

#[derive(Default)]
struct Row {
    pieces: Vec<Piece>,
    width: usize,
}

pub(crate) struct Document {
    spans: Vec<Span>,
    columns: usize,
    rows: Vec<Row>,
    // A find inside a command opens its complete record and reveals the
    // matching character in the visible label after line wrapping.
    reveal_first_span: Option<usize>,
}

// Split on commas outside quoted strings. Labels and A="..." may contain
// commas and escaped quotes, including the search term in native FF: links.
fn arguments(src: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    src.split(move |c| {
        if escaped {
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if c == ',' && !quoted {
            return true;
        }
        false
    })
    .map(str::trim)
}

fn quoted(s: &str) -> Option<String> {
    let s = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

#[derive(Clone, Copy, Default)]
struct Formatting {
    style: Style,
    defaults: Style,
}

/// Interpret one dollar command, shared by the renderer and link destination scan.
fn command(token: &str, format: &mut Formatting) -> (Option<Span>, Option<String>) {
    let mut args = arguments(token);
    let flags = args.next().unwrap_or_default();
    let cmd = flags.split(['+', '-']).next().unwrap_or_default();
    let first = args.next().unwrap_or_default();
    let style = &mut format.style;
    let defaults = &mut format.defaults;
    let mut link = None;
    let mut anchor = None;
    let mut run_style = *style;
    let text = match cmd {
        "FG" => {
            style.fg = color_number(first).or(defaults.fg);
            None
        }
        "BG" => {
            style.bg = color_number(first).or(defaults.bg);
            None
        }
        "FD" => {
            defaults.fg = color_number(first);
            style.fg = defaults.fg;
            None
        }
        "BD" => {
            defaults.bg = color_number(first);
            style.bg = defaults.bg;
            None
        }
        "UL" => {
            style.underline = first == "1";
            None
        }
        "CR" | "SR" | "PB" => Some("\n".into()),
        "TB" => Some("    ".into()),
        "TX" | "TR" | "LK" | "BT" | "MA" | "MU" | "SP" | "AN" => {
            let label = quoted(first);
            let aux = args.find_map(|arg| arg.strip_prefix("A=").and_then(quoted));
            if cmd == "LK" {
                link = aux
                    .as_deref()
                    .or(label.as_deref())
                    .and_then(LocalLink::parse);
            } else if cmd == "AN" {
                anchor = aux;
            }
            run_style.centered = cmd == "TX" && flags.contains("+CX");
            run_style.heading = cmd == "TR" || run_style.centered;
            label
        }
        name => {
            if let Some(n) = COLORS.iter().position(|&c| c == name) {
                style.fg = Some(n as u8);
            }
            None
        }
    };
    (
        text.map(|text| Span {
            text,
            style: run_style,
            link,
        }),
        anchor,
    )
}

impl Document {
    pub(super) fn parse(bytes: &[u8]) -> Self {
        Self::parse_with(bytes, Formatting::default())
    }

    fn parse_with(bytes: &[u8], mut format: Formatting) -> Self {
        let text = decode(bytes.split(|&b| b == 0).next().unwrap_or_default());
        let mut doc = Self {
            spans: Vec::new(),
            columns: 0,
            rows: Vec::new(),
            reveal_first_span: None,
        };
        let mut rest = text.as_str();
        while let Some((plain, command_body)) = rest.split_once('$') {
            doc.push(plain, format.style, None);
            let Some((token, after)) = command_body.split_once('$') else {
                doc.push("$", format.style, None);
                rest = command_body;
                break;
            };
            rest = after;
            if token.is_empty() {
                doc.push("$", format.style, None);
                continue;
            }
            if let (Some(span), _) = command(token, &mut format) {
                doc.push(&span.text, span.style, span.link);
            }
        }
        doc.push(rest, format.style, None);
        doc
    }

    fn push(&mut self, text: &str, style: Style, link: Option<LocalLink>) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.style == style
            && last.link == link
        {
            last.text.push_str(text);
        } else {
            self.spans.push(Span {
                text: text.into(),
                style,
                link,
            });
        }
    }

    // Monospace reflow lets the scroll area render only visible rows even for
    // a one-MiB selection. Pieces borrow ranges in the parsed text spans.
    fn wrap(&mut self, columns: usize) {
        if self.columns == columns {
            return;
        }
        self.columns = columns;
        self.rows.clear();
        let mut row = Row::default();
        for (span, run) in self.spans.iter().enumerate() {
            let mut offset = 0;
            for word in run.text.split_inclusive([' ', '\n']) {
                let letters = word.trim_end_matches([' ', '\n']).chars().count();
                if row.width > 0 && letters <= columns && row.width + letters > columns {
                    self.rows.push(std::mem::take(&mut row));
                }
                for c in word.chars() {
                    let end = offset + c.len_utf8();
                    if c == '\n' {
                        self.rows.push(std::mem::take(&mut row));
                    } else {
                        if row.width == columns {
                            self.rows.push(std::mem::take(&mut row));
                        }
                        if let Some(last) = row.pieces.last_mut()
                            && last.span == span
                            && last.bytes.end == offset
                        {
                            last.bytes.end = end;
                        } else {
                            row.pieces.push(Piece {
                                span,
                                bytes: offset..end,
                            });
                        }
                        row.width += 1;
                    }
                    offset = end;
                }
            }
        }
        self.rows.push(row);
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, reset_scroll: bool) -> Option<LocalLink> {
        let mut open = None;
        egui::Frame::new()
            .fill(Color32::WHITE)
            .inner_margin(5)
            .show(ui, |ui| {
                let font = egui::FontId::monospace(14.0);
                let (cell, height) =
                    ui.fonts_mut(|fonts| (fonts.glyph_width(&font, 'M'), fonts.row_height(&font)));
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                ui.spacing_mut().interact_size.y = height;
                // Leave room for the scrollbar when it becomes visible.
                self.wrap(((ui.available_width() - 12.0) / cell).floor().max(1.0) as usize);
                let mut scroll = super::link_scroll(egui::ScrollArea::vertical(), reset_scroll);
                if let Some(pos) = self.reveal_first_span.take()
                    && let Some(row) = self.rows.iter().position(|row| {
                        row.pieces
                            .iter()
                            .any(|p| p.span == 0 && p.bytes.contains(&pos))
                    })
                {
                    scroll = scroll.vertical_scroll_offset(row as f32 * height);
                }
                scroll.auto_shrink([false, false]).show_rows(
                    ui,
                    height,
                    self.rows.len(),
                    |ui, range| {
                        for row in &self.rows[range] {
                            ui.horizontal(|ui| {
                                if row
                                    .pieces
                                    .first()
                                    .is_some_and(|p| self.spans[p.span].style.centered)
                                {
                                    ui.add_space(
                                        (ui.available_width() - row.width as f32 * cell).max(0.0)
                                            / 2.0,
                                    );
                                }
                                for piece in &row.pieces {
                                    let span = &self.spans[piece.span];
                                    let style = span.style;
                                    let mut text =
                                        egui::RichText::new(&span.text[piece.bytes.clone()])
                                            .font(font.clone())
                                            .color(color(style.fg.unwrap_or(
                                                if span.link.is_some() { 1 } else { 0 },
                                            )));
                                    if let Some(bg) = style.bg {
                                        text = text.background_color(color(bg));
                                    }
                                    if style.heading || style.underline || span.link.is_some() {
                                        text = text.underline();
                                    }
                                    if let Some(path) = &span.link {
                                        if ui.link(text).on_hover_text(&path.description).clicked()
                                        {
                                            open = Some(path.clone());
                                        }
                                    } else {
                                        ui.add(egui::Label::new(text).extend());
                                    }
                                }
                            });
                        }
                    },
                );
            });
        open
    }
}

fn disk_name(s: &str) -> Option<Vec<u8>> {
    s.chars()
        .map(|c| {
            if c.is_ascii() {
                Some(c as u8)
            } else {
                EXTENDED
                    .chars()
                    .position(|ch| ch == c)
                    .map(|i| 0x80 + i as u8)
            }
        })
        .collect()
}

pub(super) fn open_link(mv: &mut MountedVolume, link: &LocalLink) -> Result<(), String> {
    let source = &mv
        .preview
        .as_ref()
        .ok_or("Open a document preview first.")?
        .entry;
    let mut stable = mv.preview_reader(source)?;
    let image = stable.as_mut().unwrap_or(&mut mv.img);
    let path = link.path.as_str();
    let mut trail = mv.breadcrumbs.clone();
    if path.starts_with('/') || path.starts_with("~/") {
        trail.truncate(1);
    }
    let path = path
        .strip_prefix("~/")
        .map_or_else(|| path.to_owned(), |rest| format!("/Home/{rest}"));
    let mut parts = path.split('/').filter(|s| !s.is_empty()).peekable();
    let missing = || format!("Could not find {path} on this volume.");
    while let Some(part) = parts.next() {
        match part {
            "." => continue,
            ".." => {
                if trail.len() == 1 {
                    return Err(missing());
                }
                trail.pop();
                continue;
            }
            _ => {}
        }
        let name = disk_name(part).ok_or_else(missing)?;
        let parent = trail.last().ok_or_else(missing)?.clus;
        let entries = image.read_dir(parent).map_err(|e| e.to_string())?;
        let mut live = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.attr.is_deleted());
        if parts.peek().is_some() {
            let (_, entry) = live
                .find(|(_, e)| e.name == name && e.attr.is_dir())
                .ok_or_else(missing)?;
            trail.push(BreadcrumbEntry {
                name: entry.name_str().into_owned(),
                clus: entry.clus,
            });
        } else {
            let (index, entry) = live
                .clone()
                .find(|(_, e)| e.name == name)
                .or_else(|| {
                    let archive_name = z_filename(&name);
                    let mut files = live.filter(|(_, e)| !e.attr.is_dir());
                    // Prefer the name compression produces over older spellings such as README.Z.
                    files
                        .clone()
                        .find(|(_, e)| e.name == archive_name)
                        .or_else(|| files.find(|(_, e)| unz_filename(&e.name) == name))
                })
                .filter(|(_, e)| !e.attr.is_dir())
                .ok_or_else(missing)?;
            let mut preview = super::read_preview(image, entry).map_err(|e| e.to_string())?;
            link.follow(image, &mut preview)?;
            mv.current_dir_clus = parent;
            mv.breadcrumbs = trail;
            mv.select_live(index, entry);
            mv.preview = Some(preview);
            mv.preview_error = None;
            return Ok(());
        }
    }
    Err(missing())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_commands_styles_links_and_binary_resource_boundary() {
        let doc = Document::parse(b"$WW,1$$FG,5$$TX+CX,\"DolDoc Overview\"$$FG$\r\n$BG,BLUE$text $$ $LK,\"Doc, A\",A=\"FI:::/Doc/Test.DD\"$$BG$\n$TR,\"Section\"$$MA,\"Run\",LM=\"ExeFile(123);\"$x\x05\x82\0BINARY$LK,\"::/Ignored\"$");
        let text = doc
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect::<String>();
        assert_eq!(text, "DolDoc Overview\ntext $ Doc, A\nSectionRunxé");
        assert!(doc.spans[0].style.centered);
        assert_eq!(doc.spans[0].style.fg, Some(5));
        let link = doc.spans.iter().find(|s| s.link.is_some()).unwrap();
        assert_eq!(link.style.bg, Some(1));
        assert_eq!(
            link.link.as_ref().map(|link| link.path.as_str()),
            Some("/Doc/Test.DD")
        );
        assert!(
            doc.spans
                .iter()
                .any(|s| s.style.heading && s.text == "Section")
        );
    }

    #[test]
    fn file_links_remain_local_and_section_links_keep_the_target_file() {
        for (native, path) in [
            ("::/Doc/Widget.DD", "/Doc/Widget.DD"),
            ("PI:../Kernel/KernelA.HH", "../Kernel/KernelA.HH"),
            ("FL:::/Kernel/KernelA.HH,200", "/Kernel/KernelA.HH"),
            ("FF:Text.HC,foo:5", "Text.HC"),
        ] {
            assert_eq!(LocalLink::parse(native).unwrap().path, path);
        }
        for unsupported in [
            "https://a.tld/",
            "FI:C:/file",
            "HI:DolDoc",
            "MN:Print",
            "//host/f",
            r"C:\file",
        ] {
            assert!(LocalLink::parse(unsupported).is_none(), "{unsupported}");
        }
        assert_eq!(decode(&[0xe0, 0x82, 0xc4]), "αé─");
        assert_eq!(disk_name("αé─"), Some(vec![0xe0, 0x82, 0xc4]));
    }

    #[test]
    fn official_help_opens_with_a_link_to_its_archived_overview_when_available() {
        let Some(iso) = crate::stock_iso() else {
            return;
        };
        let mut image = paladin_core::RedSeaImage::mount(
            std::fs::File::open(iso).unwrap(),
            paladin_core::iso::VOLUME_BYTE_OFFSET,
        )
        .unwrap();
        let bytes = image.open("/Doc/DolDoc.DD.Z").unwrap();
        let doc = Document::parse(&paladin_core::compression::decompress(&bytes).unwrap());
        let path = &doc.spans.iter().find_map(|s| s.link.as_ref()).unwrap().path;
        assert_eq!(path, "/Doc/DolDocOverview.DD");
        let overview = image.open(&format!("{path}.Z")).unwrap();
        let doc = Document::parse(&paladin_core::compression::decompress(&overview).unwrap());
        assert!(
            doc.spans
                .iter()
                .any(|s| s.style.heading && s.text == "DolDoc Overview")
        );
    }
}
