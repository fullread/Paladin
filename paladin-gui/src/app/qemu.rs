use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui;
use paladin_core::RedSeaImage;

use crate::state::{MountedVolume, PendingAction};

pub(crate) struct Session {
    child: Child,
    diagnostics: Option<JoinHandle<String>>,
    // The mounted writer already excludes competing editors. A reader needs
    // its own lock until the child exits, including during Session::drop.
    _read_lock: Option<RedSeaImage<File>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn find_qemu() -> Option<PathBuf> {
    let binary = if cfg!(windows) {
        "qemu-system-x86_64.exe"
    } else {
        "qemu-system-x86_64"
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(binary))
        .find(|path| path.is_file());
    #[cfg(windows)]
    let found = found.or_else(|| {
        std::env::var_os("ProgramFiles")
            .map(|dir| PathBuf::from(dir).join("qemu").join(binary))
            .filter(|p| p.is_file())
    });
    found
}

fn command(executable: &Path, image: &Path) -> Command {
    let mut cmd = Command::new(executable);
    cmd.args([
        "-m", "512", "-smp", "2", "-boot", "order=d", "-nic", "none", "-cdrom",
    ])
    .arg(image)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // Keep the graphical display, suppress the extra console.
    }
    cmd
}

fn guest_read_lock(
    mv: &MountedVolume,
    path: &Path,
) -> paladin_core::Result<Option<RedSeaImage<File>>> {
    mv.read_only
        .then(|| mv.img.reopen_for_stable_inspection(path))
        .transpose()
}

fn launch(
    executable: &Path,
    image: &Path,
    read_lock: Option<RedSeaImage<File>>,
) -> io::Result<Session> {
    let mut child = command(executable, image).spawn()?;
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut session = Session {
        child,
        diagnostics: None,
        _read_lock: read_lock,
    };
    session.diagnostics = Some(
        std::thread::Builder::new()
            .name("qemu-stderr".into())
            .spawn(move || {
                let mut tail = Vec::new();
                let mut buf = [0; 2048];
                while let Ok(count) = stderr.read(&mut buf) {
                    if count == 0 {
                        break;
                    }
                    tail.extend_from_slice(&buf[..count]);
                    if tail.len() > 4096 {
                        tail.drain(..tail.len() - 4096);
                    }
                }
                String::from_utf8_lossy(&tail).trim().to_owned()
            })?,
    );
    Ok(session)
}

pub(super) fn start(mv: &mut MountedVolume) {
    let result = (|| -> anyhow::Result<Option<Session>> {
        let image = mv.path.canonicalize()?;
        let read_lock = guest_read_lock(mv, &image)?;
        paladin_core::iso::check_bootable_iso(&image)?;
        let Some(program) = find_qemu().or_else(|| {
            rfd::FileDialog::new()
                .set_title("Select the QEMU x86_64 system emulator")
                .pick_file()
        }) else {
            return Ok(None);
        };
        Ok(Some(launch(&program, &image, read_lock)?))
    })();
    mv.pending = match result {
        Ok(session) => session.map(PendingAction::Qemu),
        Err(e) => Some(PendingAction::ConversionError {
            title: "Could not boot in QEMU",
            message: e.to_string(),
        }),
    };
}

pub(super) fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    let Some(PendingAction::Qemu(session)) = mv.pending.as_mut() else {
        return;
    };
    match session.child.try_wait() {
        Ok(None) => {
            egui::Modal::new(egui::Id::unique("qemu_running")).show(ctx, |ui| {
                ui.heading("Running in QEMU");
                ui.label("Close the QEMU window to return to Paladin.");
            });
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        Ok(Some(status)) if status.success() => mv.pending = None,
        result => {
            let message = match result {
                Ok(Some(status)) => {
                    let detail = session
                        .diagnostics
                        .take()
                        .and_then(|t| t.join().ok())
                        .unwrap_or_default();
                    format!("QEMU exited with {status}. {detail}")
                }
                Err(e) => e.to_string(),
                Ok(None) => unreachable!(),
            };
            mv.pending = Some(PendingAction::ConversionError {
                title: "QEMU stopped",
                message,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_only_guest_pins_the_mounted_image_and_excludes_editors() {
        use crate::app::{drag_tests::with_test_image, mount_image_with_mode};
        use paladin_core::open_image_for_edit;

        with_test_image(|path| {
            let reader = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
            with_test_image(|other| assert!(guest_read_lock(&reader, other).is_err()));
            let editor = open_image_for_edit(path).unwrap();
            assert!(guest_read_lock(&reader, path).is_err());
            drop(editor);

            let lock = guest_read_lock(&reader, path).unwrap().unwrap();
            assert_eq!(
                open_image_for_edit(path).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            drop(lock);

            let writer = mount_image_with_mode(path.to_owned(), 0, false).unwrap();
            assert!(guest_read_lock(&writer, path).unwrap().is_none());
        });
    }
    #[test]
    fn boot_attaches_only_the_selected_cdrom() {
        let path = Path::new("directory with spaces/my disc.iso");
        let cmd = command(Path::new("qemu-system-x86_64"), path);
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args,
            [
                "-m",
                "512",
                "-smp",
                "2",
                "-boot",
                "order=d",
                "-nic",
                "none",
                "-cdrom",
                path.to_str().unwrap()
            ]
        );
    }
}
