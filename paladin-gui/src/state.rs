//! State shared by the browser panels and dialogs.
//!
//! Each `AppState` variant owns the data needed to render its screen. The
//! update loop dispatches actions after rendering the active screen.

use std::fs::File;
use std::path::PathBuf;

pub(crate) use crate::dialogs::mount::MountForm;
use paladin_core::{DirEntry, FileConversion, RedSeaImage};

/// The active screen and its session data.
#[derive(Default)]
pub enum AppState {
    /// Shown once when the native window opens.
    Splash(crate::app::splash::Splash),

    /// No volume mounted. Shows the welcome panel after startup or closing a volume.
    #[default]
    NoVolume,

    /// Image selection and volume detection. Cancel restores the previous session.
    MountDialog(MountForm),

    /// Keeps the previous mounted volume open while a new disc image is created.
    CreateIso(Box<crate::app::create_iso::IsoForm>),

    /// The tree, directory listing and preview of a mounted volume.
    Mounted(Box<MountedVolume>),
}

/// A mounted RedSea volume and its browsing session.
pub struct MountedVolume {
    /// The UI owns the mount. Background inspections open separate readers.
    pub img: RedSeaImage<File>,
    /// True when the mounted file was opened with read access only.
    pub(crate) read_only: bool,
    /// Space and boot checks share a stable reader and a mount revision.
    pub(crate) status: Option<crate::app::verify::StatusInspection>,

    /// Host image path. The status bar displays its filename.
    pub path: PathBuf,

    /// Byte offset of the mounted boot sector in the host file. A volume extracted
    /// from an ISO may start at byte zero while retaining its original `drv_offset`.
    pub volume_byte_offset: u64,

    /// Cluster of the directory currently displayed in the listing.
    pub current_dir_clus: i64,

    /// Path from the root (`/`) to the current directory. Each segment stores
    /// both a display name and a cluster for navigation.
    pub breadcrumbs: Vec<BreadcrumbEntry>,

    /// Unfiltered directory slot and record selected in the listing or tree.
    pub selected_entry: Option<EntryTarget>,
    /// Visible listing row to scroll into view after opening a search result.
    pub(crate) reveal_listing_row: Option<usize>,

    /// Visibility is local to the mounted volume.
    pub show_deleted: bool,

    /// Deleted records are selected by position. A live entry can reuse
    /// both their name and their cluster.
    pub deleted_selection: Option<DeletedSelection>,

    /// Loaded on request. Selecting a file alone does not read its contents.
    pub preview: Option<PreviewState>,
    /// Error reading stored bytes for the current preview selection.
    pub preview_error: Option<String>,

    /// While a modal is active, the underlying browser panels remain visible but disabled.
    pub pending: Option<PendingAction>,

    /// Panel actions use the same handler as menu items and keyboard shortcuts.
    /// The update loop takes the request once the panels finish rendering.
    pub pending_panel_action: Option<crate::app::MenuAction>,

    /// The tree's Paste here command sets the destination for one paste attempt.
    /// Ordinary pastes use the current directory.
    pub paste_target_override: Option<i64>,

    /// Cut and Copy record the source identity. Paste validates it before reading
    /// or moving data and clears the clipboard on success.
    pub clipboard: Option<Clipboard>,

    /// A panel queues the source and destination until rendering finishes.
    pub pending_drop: Option<(EntrySource, i64)>,
}

pub struct DeletedSelection {
    pub parent: i64,
    /// Index in the unfiltered entries returned by `read_dir`.
    pub index: usize,
    pub entry: DirEntry,
}

/// The live record a user selected for an operation requiring confirmation.
/// Slot identity matters when a name is reused after deletion.
#[derive(Clone, PartialEq, Eq)]
pub struct EntryTarget {
    pub parent: i64,
    pub index: usize,
    pub entry: DirEntry,
}

impl EntryTarget {
    pub fn validate(&self, img: &mut RedSeaImage<File>, current_dir: i64) -> Result<(), String> {
        if current_dir != self.parent {
            return Err("The open folder changed. Cancel and select the entry again.".into());
        }
        let (index, entry) = unique_live_record(img, self.parent, &self.entry.name)?;
        if index != self.index || entry != self.entry {
            return Err("The selected record changed. Cancel and select the entry again.".into());
        }
        Ok(())
    }
}

impl MountedVolume {
    /// Hold a consistent view during an inspection. A writable mount already
    /// holds the editor lock. A read-only mount takes a shared lock for the scan.
    pub fn inspection_reader(&self) -> paladin_core::Result<RedSeaImage<File>> {
        if self.read_only {
            self.img.reopen_for_stable_inspection(&self.path)
        } else {
            self.img.reopen_for_inspection(&self.path)
        }
    }

    /// Keep the verified file and its live parent path stable while a read-only
    /// preview reads or exports bytes. Writable callers already own the image.
    pub(crate) fn preview_reader(
        &self,
        entry: &DirEntry,
    ) -> Result<Option<RedSeaImage<File>>, String> {
        if !self.read_only {
            return Ok(None);
        }
        let changed = "The selected file changed. Open its preview again.";
        let target = self
            .selected_entry
            .as_ref()
            .filter(|t| t.entry == *entry)
            .ok_or(changed)?;
        let mut image = self.inspection_reader().map_err(|e| e.to_string())?;
        let entries = validate_folder_trail(&mut image, self.current_dir_clus, &self.breadcrumbs)?;
        // Preview reads the chosen slot directly, including when another live
        // record has the same name. Name-based writer operations require uniqueness.
        if target.parent != self.current_dir_clus
            || entries.get(target.index) != Some(&target.entry)
        {
            return Err(changed.into());
        }
        Ok(Some(image))
    }

    pub fn selected_target(&mut self) -> Option<EntryTarget> {
        let slot = self.selected_entry.as_ref()?.index;
        let entries = self.img.read_dir(self.current_dir_clus).ok()?;
        let entry = entries.get(slot)?;
        self.is_live_selected(self.current_dir_clus, slot, entry)
            .then(|| EntryTarget {
                parent: self.current_dir_clus,
                index: slot,
                entry: entry.clone(),
            })
    }

    pub fn is_live_selected(&self, parent: i64, slot: usize, entry: &DirEntry) -> bool {
        self.selected_entry.as_ref().is_some_and(|s| {
            s.parent == parent
                && s.index == slot
                && if self.read_only {
                    s.entry == *entry
                } else {
                    // The editor owns the image and can repair a selected file in place.
                    !entry.attr.is_deleted()
                        && s.entry.name == entry.name
                        && s.entry.attr.is_dir() == entry.attr.is_dir()
                }
        })
    }

    pub fn clear_selection(&mut self) {
        self.selected_entry = None;
        self.reveal_listing_row = None;
        self.clear_preview();
        self.deleted_selection = None;
    }

    pub fn clear_preview(&mut self) {
        self.preview = None;
        self.preview_error = None;
    }

    pub fn select_deleted(&mut self, parent: i64, index: usize, entry: DirEntry) {
        debug_assert!(entry.attr.is_deleted());
        self.clear_selection();
        self.deleted_selection = Some(DeletedSelection {
            parent,
            index,
            entry,
        });
    }

    pub fn select_live(&mut self, index: usize, entry: &DirEntry) {
        if !self.is_live_selected(self.current_dir_clus, index, entry) {
            self.clear_preview();
        }
        self.deleted_selection = None;
        self.selected_entry = Some(EntryTarget {
            parent: self.current_dir_clus,
            index,
            entry: entry.clone(),
        });
    }

    pub fn is_deleted_selected(&self, parent: i64, index: usize) -> bool {
        self.deleted_selection
            .as_ref()
            .is_some_and(|s| s.parent == parent && s.index == index)
    }
}

/// A pending paste retains its source across navigation and selection changes.
#[derive(Clone)]
pub struct Clipboard {
    pub source: EntrySource,
    /// Lossy UTF-8 name for display. Operations use the raw name in `source`.
    pub source_display: String,
    /// Whether the source is a directory.
    pub is_dir: bool,
    /// Operation requested at the time of selection.
    pub mode: ClipboardMode,
}

/// How to transfer the source when the user pastes it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClipboardMode {
    /// Move the entry to a different directory using `move_between_dirs`.
    Cut,
    /// Copy the stored file or the live directory subtree into the destination.
    Copy,
}

/// A drag or clipboard source. Names are the raw bytes used by the writer.
#[derive(Clone, PartialEq, Eq)]
pub struct EntrySource {
    pub parent: i64,
    /// Index in the unfiltered entries returned by read_dir.
    pub index: usize,
    pub name: Vec<u8>,
}

impl EntrySource {
    pub fn validate(&self, img: &mut RedSeaImage<File>) -> Result<(), String> {
        let (index, _) = unique_live_record(img, self.parent, &self.name)?;
        if index != self.index {
            return Err("The selected record changed. Select the entry again.".into());
        }
        Ok(())
    }
}

// A name-based operation must resolve to the selected record unambiguously.
pub fn unique_live_record(
    img: &mut RedSeaImage<File>,
    parent: i64,
    name: &[u8],
) -> Result<(usize, DirEntry), String> {
    let entries = img.read_dir(parent).map_err(|e| e.to_string())?;
    let mut named = entries
        .into_iter()
        .enumerate()
        .filter(|(_, e)| !e.attr.is_deleted() && e.name == name);
    let record = named
        .next()
        .ok_or("The selected record changed. Select the entry again.")?;
    if named.next().is_some() {
        return Err(
            "Multiple live entries have this name. The selected record is ambiguous.".into(),
        );
    }
    Ok(record)
}

/// One step along a live directory path. Retain the exact name for
/// revalidation, even when two byte sequences look identical as text.
#[derive(Clone)]
pub struct BreadcrumbEntry {
    pub name: Vec<u8>,
    pub clus: i64,
}

/// Recheck a captured folder on a stable reader and return its current records.
pub(crate) fn validate_folder_trail(
    source: &mut RedSeaImage<File>,
    folder: i64,
    trail: &[BreadcrumbEntry],
) -> Result<Vec<DirEntry>, String> {
    let changed = "The original folder changed. Reopen the folder and try again.";
    if trail.first().map(|entry| entry.clus) != Some(source.boot().root_clus)
        || trail.last().map(|entry| entry.clus) != Some(folder)
    {
        return Err(changed.into());
    }
    for pair in trail.windows(2) {
        let child = &pair[1];
        let entries = source.read_dir(pair[0].clus).map_err(|e| e.to_string())?;
        if !entries.iter().any(|entry| {
            entry.is_live_child_dir() && entry.clus == child.clus && entry.name == child.name
        }) {
            return Err(changed.into());
        }
    }
    source.read_dir(folder).map_err(|e| e.to_string())
}

/// The stored file and, for TempleOS .Z archives, its expanded preview.
pub struct PreviewState {
    pub entry: DirEntry,
    pub stored: PreviewBytes,
    pub expanded: Option<Result<PreviewBytes, String>>,
    pub show_expanded: bool,
    pub view: PreviewView,
    pub save_error: Option<String>,
    pub document: Option<crate::panels::preview::doldoc::Document>,
    pub link_error: Option<String>,
    /// Interpretation of a window opened at a native DolDoc link destination.
    pub linked_view: Option<PreviewView>,
    pub reset_scroll: bool,
}

pub struct PreviewBytes {
    /// The displayed window and its zero-based start in this representation.
    pub bytes: Vec<u8>,
    pub offset: u64,
    pub total_size: u64,
    /// Applied, capped Keep count. The last page may contain fewer bytes.
    pub page_size: u64,
    /// Draft controls can change without replacing the displayed bytes.
    pub skip_bytes: String,
    pub max_bytes: String,
    pub page_input: String,
    pub range_error: Option<String>,
}

/// Hex shows any range. Text normally uses UTF-8. Native links can request
/// TempleOS text or a DolDoc view at a specific offset.
#[derive(Default, PartialEq, Eq, Clone, Copy)]
pub enum PreviewView {
    #[default]
    Hex,
    Text,
    Document,
}

/// Modal action and its associated form, results or background worker.
pub enum PendingAction {
    Compare(crate::app::compare::CompareWindow),
    EditCopy(crate::app::edit_copy::CopyJob),
    Find(Box<crate::app::find::FindWindow>),
    /// Hold the image's editing session while QEMU uses it as an optical disc.
    Qemu(crate::app::qemu::Session),
    /// A read-only verification worker. A modal keeps the mount stable until it finishes.
    Verify(Option<crate::app::verify::VerifyInspection>),
    /// A bitmap snapshot of the selected volume, with its current map zoom.
    AllocationMap(Option<crate::app::allocation_map::MapInspection>),
    /// Export a range of the representation shown when Save As was opened.
    SavePreview {
        target: EntryTarget,
        expanded: bool,
        skip_bytes: String,
        max_bytes: String,
        error: Option<String>,
    },

    /// Convert the file selected when the form opened. Blank fields select the whole file.
    Convert {
        target: EntryTarget,
        conversion: FileConversion,
        skip_bytes: String,
        max_bytes: String,
        error: Option<String>,
    },

    /// An operation failed before its dialog or worker could start.
    ConversionError {
        title: &'static str,
        message: String,
    },

    /// Import a host file into the current directory, optionally as a TempleOS archive.
    NewFile {
        /// The Create button requires a file selection and a nonempty target name.
        host_path: Option<PathBuf>,
        /// Editable destination name, initially the host filename.
        name: String,
        /// File size when selected, cached for display only.
        host_size: Option<u64>,
        /// Import the source bytes as a native TempleOS .Z archive.
        compress: bool,
        /// Most recent submit error, if any.
        error: Option<String>,
    },

    /// Create an empty subdirectory in the current directory.
    NewFolder {
        /// Name for the new folder.
        name: String,
        /// Most recent submit error, if any.
        error: Option<String>,
    },

    /// Report a failed paste or move, or all outcomes in a host import with failures.
    DropResult {
        /// One display name and result per item, in submission order.
        results: Vec<(String, Result<(), String>)>,
    },

    /// Rename a live file or folder in its original parent.
    Rename {
        target: EntryTarget,
        /// UTF-8 text, or space-separated hex bytes for a non-UTF-8 source.
        new_name: String,
        /// Most recent submit error, if any.
        error: Option<String>,
    },

    /// Delete the record that was selected when the confirmation opened.
    DeleteConfirm {
        target: EntryTarget,
        /// Immediate live child count shown in the confirmation, rechecked
        /// before deletion. A file has zero children. A failed initial
        /// directory read leaves the count unknown and disables deletion.
        live_child_count: Option<usize>,
        /// Most recent submit error, if any.
        error: Option<String>,
    },
}
