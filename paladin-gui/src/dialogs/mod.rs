//! Mounting and filesystem operation dialogs.
//!
//! The mount form owns its scan and volume selection. Once a volume is mounted,
//! the active dialog uses `MountedVolume::pending` for form state and errors.
//! The update loop disables the underlying panels while the dialog is open.

pub mod convert;
pub mod delete_confirm;
pub mod drop_result;
pub(crate) mod mount;
pub mod new_file;
pub mod new_folder;
pub mod rename;
pub mod save_preview;
