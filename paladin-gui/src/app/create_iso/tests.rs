use std::{
    fs,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    app::{
        PaladinApp,
        clipboard_tests::frame,
        dialog_tests::click_control,
        drag_tests::{with_mounted_volume, with_test_image},
    },
    state::AppState,
};

fn open_dialog(app: &mut PaladinApp, ctx: &egui::Context) {
    click_control(app, ctx, "File");
    click_control(app, ctx, "Create ISO…");
    assert!(matches!(app.state, AppState::CreateIso(_)));
}

#[test]
fn loading_a_recipe_restores_the_bootable_build_inputs() {
    with_test_image(|path| {
        let ctx = egui::Context::default();
        let mut app = PaladinApp {
            state: AppState::NoVolume,
        };
        open_dialog(&mut app, &ctx);
        click_control(&mut app, &ctx, "Bootable TempleOS ISO");
        let recipe_path = path.with_extension("json");
        let original = iso::BootRecipe::new(
            path.to_owned(),
            Some(64),
            path.parent().unwrap().to_owned(),
            "/Home/MyProject".into(),
        );
        original.save(&recipe_path).unwrap();
        form(&mut app).load_recipe(&recipe_path).unwrap();
        fs::remove_file(recipe_path).unwrap();
        let Some(Source::Project(recipe, replace)) = form(&mut app).source() else {
            panic!("expected project recipe")
        };
        assert_eq!(recipe.capacity_mib, Some(64));
        assert_eq!(recipe.destination, "/Home/MyProject");
        assert_eq!(
            recipe.template.canonicalize().unwrap(),
            path.canonicalize().unwrap()
        );
        assert!(!replace);
    });
}

fn form(app: &mut PaladinApp) -> &mut IsoForm {
    let AppState::CreateIso(form) = &mut app.state else {
        panic!("expected the creation dialog")
    };
    form
}

// Substitute the native picker result; run the real worker and app transition.
fn write_to(app: &mut PaladinApp, ctx: &egui::Context, path: &Path) {
    let form = form(app);
    form.start(ctx, path.to_owned(), form.source().expect("valid source"));
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        frame(app, ctx, vec![]);
        if !matches!(&app.state, AppState::CreateIso(form) if matches!(&form.stage, Stage::Creating(..)))
        {
            break;
        }
        assert!(Instant::now() < until, "creation worker timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn new_redsea_disc_opens_for_editing_at_its_embedded_offset() {
    with_test_image(|output| {
        fs::remove_file(output).unwrap();
        let ctx = egui::Context::default();
        let mut app = PaladinApp {
            state: AppState::NoVolume,
        };
        open_dialog(&mut app, &ctx);
        let form = form(&mut app);
        assert_eq!(form.capacity, DEFAULT_CAPACITY_MIB.to_string());
        for invalid in ["0", "-1", "4096", "bad"] {
            form.capacity = invalid.into();
            assert!(form.source().is_none());
        }
        form.capacity = "1".into();
        write_to(&mut app, &ctx, output);
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("new ISO did not open")
        };
        assert_eq!(mv.path, output);
        assert_eq!(mv.volume_byte_offset, VOLUME_BYTE_OFFSET);
        mv.img.add_file(b"Note", b"editable").unwrap();
        assert_eq!(mv.img.open("/Note").unwrap(), b"editable");
    });
}

#[test]
fn source_or_destination_failure_preserves_the_previous_mount_and_writer_lock() {
    with_mounted_volume(|mut mv| {
        let original = mv.path.clone();
        mv.img.add_file(b"Original", b"still here").unwrap();
        let initial_bytes = fs::read(&original).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        open_dialog(&mut app, &ctx);
        assert!(paladin_core::open_image_for_edit(&original).is_err());
        write_to(&mut app, &ctx, &original);
        assert!(form(&mut app).error.is_some());
        assert_eq!(fs::read(&original).unwrap(), initial_bytes);

        click_control(&mut app, &ctx, "Bootable TempleOS ISO");
        assert!(form(&mut app).source().is_none());
        form(&mut app).select_template(original.clone());
        with_test_image(|output| {
            fs::remove_file(output).unwrap();
            write_to(&mut app, &ctx, output);
            assert!(form(&mut app).error.is_some());
            assert!(
                matches!(form(&mut app).source(), Some(Source::Template(path, None)) if path == original)
            );
            assert!(!output.exists());
        });
        click_control(&mut app, &ctx, "Cancel");
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("old mount lost")
        };
        assert_eq!(mv.path, original);
        assert_eq!(mv.img.open("/Original").unwrap(), b"still here");
    });
}

#[test]
fn recipe_outputs_protect_read_only_mount_and_its_hard_links() {
    with_test_image(|original| {
        with_test_image(|alias| {
            fs::remove_file(alias).unwrap();
            fs::hard_link(original, alias).unwrap();
            let before = fs::read(original).unwrap();
            let volume = super::super::mount_image_with_mode(original.to_owned(), 0, true).unwrap();
            let mut dialog = IsoForm::new(Some(Box::new(volume)));
            let ctx = egui::Context::default();
            with_test_image(|template| {
                let recipe = iso::BootRecipe::new(
                    template.to_owned(),
                    None,
                    template.parent().unwrap().to_owned(),
                    "/Project".into(),
                );
                for destination in [original, alias] {
                    let error = dialog.save_recipe(recipe.clone(), destination).unwrap_err();
                    assert!(error.to_string().contains("mounted image"), "{error}");
                    dialog.start(
                        &ctx,
                        destination.to_owned(),
                        Source::Project(recipe.clone(), true),
                    );
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while matches!(dialog.stage, Stage::Creating(..)) {
                        assert!(Instant::now() < deadline, "recipe build timed out");
                        dialog.poll();
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    assert!(dialog.error.as_deref().unwrap().contains("mounted image"));
                    assert_eq!(fs::read(destination).unwrap(), before);
                }
                with_test_image(|other| {
                    dialog.save_recipe(recipe, other).unwrap();
                    assert_eq!(
                        iso::BootRecipe::load(other).unwrap().destination,
                        "/Project"
                    );
                });
            });
        });
    });
}

#[test]
fn boot_capacity_defaults_to_source_and_keeps_its_own_value_across_mode_changes() {
    let mut app = PaladinApp {
        state: AppState::NoVolume,
    };
    let ctx = egui::Context::default();
    open_dialog(&mut app, &ctx);
    click_control(&mut app, &ctx, "Bootable TempleOS ISO");
    form(&mut app).select_template(PathBuf::from("template.iso"));
    assert!(matches!(
        form(&mut app).source(),
        Some(Source::Template(_, None))
    ));
    click_control(&mut app, &ctx, "Source size");
    frame(&mut app, &ctx, vec![egui::Event::Text("64".into())]);
    assert!(matches!(
        form(&mut app).source(),
        Some(Source::Template(_, Some(64)))
    ));
    click_control(&mut app, &ctx, "Blank RedSea data ISO");
    assert!(matches!(
        form(&mut app).source(),
        Some(Source::Blank(DEFAULT_CAPACITY_MIB))
    ));
    click_control(&mut app, &ctx, "Bootable TempleOS ISO");
    assert_eq!(form(&mut app).boot_capacity, "64");
    for invalid in ["0", "-1", "32.5", "4096", "bad"] {
        form(&mut app).boot_capacity = invalid.into();
        assert!(form(&mut app).source().is_none());
    }
}

#[test]
fn boot_capacity_checks_source_size_then_opens_an_enlarged_disc_for_new_files() {
    let Some(distribution) = crate::stock_iso() else {
        return;
    };
    with_test_image(|output| {
        fs::remove_file(output).unwrap();
        let mut app = PaladinApp {
            state: AppState::NoVolume,
        };
        let ctx = egui::Context::default();
        open_dialog(&mut app, &ctx);
        click_control(&mut app, &ctx, "Bootable TempleOS ISO");
        form(&mut app).select_template(distribution);
        assert_eq!(form(&mut app).template_min_mib, Some(17));
        form(&mut app).boot_capacity = "1".into();
        assert!(form(&mut app).source().is_none());
        assert!(!output.exists());

        form(&mut app).boot_capacity = "32".into();
        write_to(&mut app, &ctx, output);
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("enlarged bootable image did not open");
        };
        assert_eq!(mv.img.boot().sects, 32 * 1024 * 1024 / 512);
        mv.img.add_file(b"NewNote.TXT", b"Room to grow").unwrap();
        assert_eq!(mv.img.open("/NewNote.TXT").unwrap(), b"Room to grow");
    });
}

#[test]
fn standard_iso_shows_its_destination_and_returns_to_the_previous_workspace() {
    with_mounted_volume(|mv| {
        with_test_image(|folder| {
            with_test_image(|output| {
                fs::remove_file(folder).unwrap();
                fs::create_dir(folder).unwrap();
                fs::write(folder.join("NOTE.TXT"), b"Standard ISO").unwrap();
                fs::remove_file(output).unwrap();
                let original = mv.path.clone();
                let mut app = PaladinApp {
                    state: AppState::Mounted(Box::new(mv)),
                };
                let ctx = egui::Context::default();
                open_dialog(&mut app, &ctx);
                click_control(&mut app, &ctx, "Standard data ISO from folder");
                assert!(form(&mut app).source().is_none());
                form(&mut app).folder = Some(folder.to_owned());
                write_to(&mut app, &ctx, output);
                assert!(matches!(&form(&mut app).stage, Stage::Created(path) if path == output));
                assert!(form(&mut app).error.is_none());
                assert_eq!(&fs::read(output).unwrap()[32769..32774], b"CD001");
                click_control(&mut app, &ctx, "Done");
                assert!(matches!(&app.state, AppState::Mounted(mv) if mv.path == original));
                fs::remove_file(folder.join("NOTE.TXT")).unwrap();
                fs::remove_dir(folder).unwrap();
            })
        })
    });
}

#[test]
fn mount_error_after_publication_allows_reopening_the_created_iso() {
    with_test_image(|output| {
        // An external process can lock a published ISO before the GUI opens it.
        fs::remove_file(output).unwrap();
        iso::create_data_iso(output, 1).unwrap();
        let lock = paladin_core::open_image_for_edit(output).unwrap();
        let (send, result) = mpsc::channel();
        send.send(Ok(())).unwrap();
        let mut form = IsoForm::new(None);
        form.stage = Stage::Creating(output.into(), result);
        assert!(form.poll().is_none());
        assert!(matches!(&form.stage, Stage::Created(path) if path == output));
        assert!(
            form.error
                .as_ref()
                .unwrap()
                .contains("Could not open the new RedSea volume")
        );
        drop(lock);
        let mut app = PaladinApp {
            state: AppState::CreateIso(Box::new(form)),
        };
        click_control(&mut app, &egui::Context::default(), "Retry open");
        assert!(matches!(&app.state, AppState::Mounted(mv) if mv.path == output));
    });
}
