//! Resolve the local editor link types in TempleOS Adam/DolDoc/DocLink.HC.

use std::fs::File;
use std::io::{self, Write};

use paladin_core::{RedSeaImage, compression};

use super::{Document, Formatting, command, decode, disk_name};
use crate::panels::preview::PREVIEW_BYTE_CAP;
use crate::state::{PreviewState, PreviewView};

#[derive(Clone, PartialEq, Eq)]
enum Destination {
    Start,
    Line(u64),
    Anchor(String),
    Find(String, u64),
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::panels::preview) struct LocalLink {
    pub(super) path: String,
    pub(super) description: String,
    plain: bool,
    destination: Destination,
}

impl LocalLink {
    pub(super) fn parse(target: &str) -> Option<Self> {
        let (kind, rest) = match target.split_once(':') {
            Some((kind, rest)) if kind.len() == 2 => (kind.to_ascii_uppercase(), rest),
            _ => ("FI".into(), target),
        };
        let (path, destination) = match kind.as_str() {
            "FI" | "PI" => (rest, Destination::Start),
            "FL" | "PL" | "FA" | "FF" | "PF" => {
                // EdLinkCvt splits at the final comma (filenames may contain commas).
                let (path, arg) = rest.rsplit_once(',')?;
                if arg.is_empty() {
                    return None;
                }
                let dest = match kind.as_str() {
                    "FL" | "PL" => Destination::Line(positive(arg)?),
                    "FA" => Destination::Anchor(arg.into()),
                    _ => {
                        let (needle, count) = match arg.rsplit_once(':') {
                            Some((s, n)) => (s, positive(n)?),
                            None => (arg, 1),
                        };
                        if needle.is_empty() {
                            return None;
                        }
                        Destination::Find(needle.into(), count)
                    }
                };
                (path, dest)
            }
            _ => return None,
        };
        let path = path
            .strip_prefix("::")
            .or_else(|| path.strip_prefix(':'))
            .filter(|p| p.starts_with('/'))
            .unwrap_or(path);
        if path.is_empty()
            || path.contains([':', '\\'])
            || path.starts_with("//")
            || path.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            plain: kind.starts_with('P'),
            path: path.into(),
            description: target.into(),
            destination,
        })
    }

    pub(super) fn follow(
        &self,
        image: &mut RedSeaImage<File>,
        preview: &mut PreviewState,
    ) -> Result<(), String> {
        if !self.plain && self.destination == Destination::Start {
            return Ok(());
        }
        if let Some(Err(error)) = &preview.expanded {
            return Err(format!("Cannot follow {}: {error}", self.description));
        }
        let mut scan = Scanner::new(self)?;
        let content = preview.content();
        let prefix = content.bytes.len() as u64;
        let total = content.total_size;
        scan.consume(&content.bytes).map_err(|e| e.to_string())?;
        // One pass over the expansion for the search, and one bounded preview
        // window. Never materialize the complete expansion to follow a link.
        let storage;
        let need_archive = !scan.stopped || scan.location.is_some_and(|pos| pos > 0);
        let archive = if preview.show_expanded && prefix < total && need_archive {
            Some(
                if preview.stored.bytes.len() as u64 == preview.stored.total_size {
                    preview.stored.bytes.as_slice()
                } else {
                    storage = image.read_file(&preview.entry).map_err(|e| e.to_string())?;
                    &storage[..]
                },
            )
        } else {
            None
        };
        if !scan.stopped && prefix < total {
            if let Some(archive) = archive {
                // The sink stops the decoder after a hit or the text-ending NUL.
                let result =
                    compression::decompress_range_to(archive, prefix, total - prefix, &mut scan);
                if !scan.stopped {
                    result.map_err(|e| e.to_string())?;
                }
            } else {
                while !scan.stopped && scan.offset < total {
                    let bytes = image
                        .read_file_range(&preview.entry, scan.offset, 64 * 1024)
                        .map_err(|e| e.to_string())?;
                    scan.consume(&bytes).map_err(|e| e.to_string())?;
                }
            }
        }
        scan.end();
        let offset = scan
            .location
            .ok_or_else(|| format!("Destination not found: {}", self.description))?;
        if offset > 0 {
            let bytes = if prefix == total {
                preview.content().bytes[offset as usize..].to_vec()
            } else if let Some(archive) = archive {
                compression::decompress_range(archive, offset, PREVIEW_BYTE_CAP as u64)
                    .map_err(|e| e.to_string())?
            } else {
                image
                    .read_file_range(&preview.entry, offset, PREVIEW_BYTE_CAP as u64)
                    .map_err(|e| e.to_string())?
            };
            let content = preview.content_mut();
            content.bytes = bytes;
            content.offset = offset;
            content.skip_bytes = offset.to_string();
        }
        preview.view = if self.plain {
            PreviewView::Text
        } else {
            PreviewView::Document
        };
        preview.linked_view = Some(preview.view);
        if !self.plain {
            let mut doc = Document::parse_with(&preview.content().bytes, scan.format);
            doc.reveal_first_span = scan.in_label;
            preview.document = Some(doc);
        }
        Ok(())
    }
}

fn positive(text: &str) -> Option<u64> {
    text.parse().ok().filter(|n| *n > 0)
}

/// Match across read boundaries. DocFind counts the first ASCII-insensitive
/// match in each native text entry or command label, once per entry.
struct Needle {
    bytes: Vec<u8>,
    fallback: Vec<usize>,
    prefix: usize,
    matched_entry: bool,
    remaining: u64,
}

impl Needle {
    fn new(text: &str, remaining: u64) -> Option<Self> {
        let bytes = disk_name(text)?.to_ascii_lowercase();
        let mut fallback = vec![0; bytes.len()];
        let mut prefix = 0;
        for i in 1..bytes.len() {
            while prefix > 0 && bytes[i] != bytes[prefix] {
                prefix = fallback[prefix - 1];
            }
            if bytes[i] == bytes[prefix] {
                prefix += 1;
            }
            fallback[i] = prefix;
        }
        Some(Self {
            bytes,
            fallback,
            prefix: 0,
            matched_entry: false,
            remaining,
        })
    }

    fn next_entry(&mut self) {
        self.prefix = 0;
        self.matched_entry = false;
    }

    fn feed(&mut self, byte: u8) -> bool {
        if self.matched_entry {
            return false;
        }
        let b = byte.to_ascii_lowercase();
        while self.prefix > 0 && self.bytes[self.prefix] != b {
            self.prefix = self.fallback[self.prefix - 1];
        }
        if self.bytes[self.prefix] == b {
            self.prefix += 1;
        }
        if self.prefix == self.bytes.len() {
            self.matched_entry = true;
            self.remaining -= 1;
            return self.remaining == 0;
        }
        false
    }
}

struct Scanner<'a> {
    link: &'a LocalLink,
    needle: Option<Needle>,
    offset: u64,
    line: u64,
    after_cr: bool,
    token_start: Option<u64>,
    token: Vec<u8>,
    format: Formatting,
    location: Option<u64>,
    in_label: Option<usize>,
    stopped: bool,
}

impl<'a> Scanner<'a> {
    fn new(link: &'a LocalLink) -> Result<Self, String> {
        let needle = if let Destination::Find(text, n) = &link.destination {
            Some(Needle::new(text, *n).ok_or("Search text cannot be represented in TempleOS")?)
        } else {
            None
        };
        Ok(Self {
            link,
            needle,
            offset: 0,
            line: 1,
            after_cr: false,
            token_start: None,
            token: Vec::new(),
            format: Formatting::default(),
            location: None,
            in_label: None,
            stopped: false,
        })
    }

    fn at_line(&self) -> bool {
        self.link.destination == Destination::Start
            || self.link.destination == Destination::Line(self.line)
    }

    fn end(&mut self) {
        if !self.stopped && self.at_line() {
            self.location = Some(self.offset);
        }
        self.stopped = true;
    }

    fn end_entry(&mut self) {
        if let Some(needle) = &mut self.needle {
            needle.next_entry();
        }
    }

    fn close_token(&mut self, start: u64) {
        let (span, anchor) = if self.token.is_empty() {
            (
                Some(super::Span {
                    text: "$".into(),
                    style: self.format.style,
                    link: None,
                }),
                None,
            )
        } else {
            command(&decode(&self.token), &mut self.format)
        };
        if let Destination::Anchor(name) = &self.link.destination
            && anchor.as_ref() == Some(name)
        {
            self.location = Some(start);
        } else if let Some(span) = span {
            for (i, _) in span.text.match_indices('\n') {
                self.line += 1;
                if self.at_line() && i + 1 < span.text.len() {
                    self.location = Some(start);
                    self.in_label = Some(i + 1);
                    break;
                }
            }
            if let Some(needle) = &mut self.needle
                && let Some(tag) = disk_name(&span.text)
                && let Some(i) = tag.into_iter().position(|b| needle.feed(b))
            {
                self.location = Some(start);
                self.in_label = span
                    .text
                    .char_indices()
                    .nth(i + 1 - needle.bytes.len())
                    .map(|(offset, _)| offset);
            }
        }
        self.token.clear();
        self.end_entry();
    }

    fn consume(&mut self, bytes: &[u8]) -> io::Result<()> {
        for &b in bytes {
            if self.stopped {
                break;
            }
            if std::mem::take(&mut self.after_cr) && b == b'\n' {
                self.offset += 1;
                continue;
            }
            if self.at_line() || b == 0 {
                self.end();
                break;
            }
            if let Some(start) = self.token_start {
                if b == b'$' {
                    self.close_token(start);
                    self.token_start = None;
                } else {
                    if self.token.len() == PREVIEW_BYTE_CAP {
                        return Err(io::Error::other(
                            "DolDoc command exceeds the preview window",
                        ));
                    }
                    self.token.push(b);
                }
            } else if b == b'$' && !self.link.plain {
                self.end_entry();
                self.token_start = Some(self.offset);
            } else if matches!(b, b'\r' | b'\n' | b'\t' | 5) {
                self.end_entry();
                self.after_cr = b == b'\r';
                if matches!(b, b'\r' | b'\n') {
                    self.line += 1;
                }
            } else if let Some(needle) = &mut self.needle
                && needle.feed(b)
            {
                self.location = Some(self.offset + 1 - needle.bytes.len() as u64);
            }
            self.stopped = self.location.is_some();
            self.offset += 1;
        }
        Ok(())
    }
}

impl Write for Scanner<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.consume(bytes)?;
        if self.stopped {
            Err(io::Error::other("end of link search"))
        } else {
            Ok(bytes.len())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
