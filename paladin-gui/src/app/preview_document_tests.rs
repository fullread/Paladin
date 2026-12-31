use super::{
    PaladinApp,
    dialog_tests::click_control,
    drag_tests::{with_mounted_volume, with_mounted_volume_of_size},
    preview_save_tests::{mounted, preview_file},
};
use crate::{
    panels::preview,
    state::{AppState, PreviewView},
};

#[test]
fn doldoc_link_opens_readme_after_in_image_compression() {
    with_mounted_volume(|mut mv| {
        let contents = b"Project notes\n";
        mv.img
            .add_file(b"Index.DD", b"$LK,\"Read project notes\",A=\"FI:README\"$")
            .unwrap();
        // The canonical archive must win even when this older spelling appears first.
        mv.img
            .add_file(
                b"README.Z",
                &paladin_core::compression::compress(b"Other notes").unwrap(),
            )
            .unwrap();
        let root = mv.img.boot().root_clus;
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = eframe::egui::Context::default();
        let follow_link = |app: &mut PaladinApp| {
            preview_file(mounted(app), "/Index.DD");
            click_control(app, &ctx, "Read project notes");
        };

        follow_link(&mut app);
        let mv = mounted(&mut app);
        assert_eq!(mv.preview.as_ref().unwrap().entry.name, b"README.Z");
        mv.img.add_file(b"README", contents).unwrap();
        follow_link(&mut app);
        let mv = mounted(&mut app);
        assert_eq!(mv.preview.as_ref().unwrap().entry.name, b"README");
        assert_eq!(
            mv.img.compress_file_in(root, b"README").unwrap(),
            b"README..Z"
        );

        follow_link(&mut app);
        let mv = mounted(&mut app);
        assert_eq!(mv.selected_target().unwrap().entry.name, b"README..Z");
        let preview = mv.preview.as_ref().unwrap();
        assert_eq!(preview.entry.name, b"README..Z");
        assert!(preview.show_expanded);
        assert_eq!(
            preview.expanded.as_ref().unwrap().as_ref().unwrap().bytes,
            contents
        );
    });
}

#[test]
fn document_preview_follows_local_links_and_preserves_the_other_byte_views() {
    with_mounted_volume(|mut mv| {
        let docs = mv.img.mkdir(b"Docs").unwrap();
        let plain = b"$FG,5$$TX+CX,\"Contents\"$$FG$\n$LK,\"Article\",A=\"FI:::/Docs/Article.DD\"$";
        let article =
            b"$LK,\"Missing\",A=\"FI:Lost.DD\"$\n$LK,\"Contents\",A=\"../Index.DD\"$\0\xfe\xff";
        mv.img.add_file(b"Index.DD", plain).unwrap();
        mv.img
            .add_file_in(
                docs,
                b"Article.DD.Z",
                &paladin_core::compression::compress(article).unwrap(),
            )
            .unwrap();
        preview_file(&mut mv, "/Index.DD");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = eframe::egui::Context::default();
        assert!(matches!(
            mounted(&mut app).preview.as_ref().unwrap().view,
            PreviewView::Document
        ));

        click_control(&mut app, &ctx, "Article");
        let mv = mounted(&mut app);
        assert_eq!(mv.breadcrumbs.last().unwrap().clus, docs);
        assert_eq!(mv.selected_target().unwrap().entry.name, b"Article.DD.Z");
        let p = mv.preview.as_ref().unwrap();
        assert!(p.show_expanded && matches!(p.view, PreviewView::Document));
        click_control(&mut app, &ctx, "Missing");
        assert!(
            mounted(&mut app)
                .preview
                .as_ref()
                .unwrap()
                .link_error
                .as_ref()
                .unwrap()
                .contains("Lost.DD")
        );
        click_control(&mut app, &ctx, "Stored archive");
        let p = mounted(&mut app).preview.as_ref().unwrap();
        assert!(!p.show_expanded && matches!(p.view, PreviewView::Hex));
        click_control(&mut app, &ctx, "Expanded");
        // Raw range inspection can move into the binary attachment.
        preview::load_range(mounted(&mut app), article.len() as u64 - 2, 2).unwrap();
        let p = mounted(&mut app).preview.as_ref().unwrap();
        assert!(matches!(p.view, PreviewView::Hex));
        assert_eq!(
            p.expanded.as_ref().unwrap().as_ref().unwrap().bytes,
            [0xfe, 0xff]
        );
        preview::load_range(mounted(&mut app), 0, article.len() as u64).unwrap();
        click_control(&mut app, &ctx, "Document");
        click_control(&mut app, &ctx, "Contents");
        let mv = mounted(&mut app);
        assert_eq!(mv.current_dir_clus, mv.img.boot().root_clus);
        assert_eq!(mv.selected_target().unwrap().entry.name, b"Index.DD");
    });
}

#[test]
fn links_land_at_lines_anchors_and_nth_matches_beyond_the_expanded_preview() {
    with_mounted_volume_of_size(512, |mut mv| {
        mv.img.add_file(b"Index.DD",
            b"$LK,\"Line\",A=\"FL:Guide.DD,3\"$\n$LK,\"Anchor\",A=\"FA:Guide.DD,Start\"$\n$LK,\"Find\",A=\"FF:Guide.DD,needle:2\"$\n$LK,\"Missing\",A=\"FA:Guide.DD,Resource\"$"
        ).unwrap();
        // The first preview ends halfway through the CRLF terminating line 1.
        let mut bytes = b"$FG,RED$".to_vec();
        bytes.resize(preview::PREVIEW_BYTE_CAP - 1, b'x');
        bytes.extend_from_slice(b"\r\n$LK,\"Go\",A=\"FI:needle\"$ NEEDLE needle\r\n");
        let line = bytes.len();
        bytes.extend_from_slice(b"Section title\n");
        let anchor = bytes.len();
        bytes.extend_from_slice(b"$AN,\"\",A=\"Start\"$The chapter\nprefix ");
        let hit = bytes.len();
        bytes.extend_from_slice(b"NeedLe in chapter\0$AN,\"\",A=\"Resource\"$");
        mv.img
            .add_file(
                b"Guide.DD.Z",
                &paladin_core::compression::compress(&bytes).unwrap(),
            )
            .unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = eframe::egui::Context::default();
        for (label, offset, first_text) in [
            ("Line", line, "Section title"),
            ("Anchor", anchor, "The chapter"),
            ("Find", hit, "NeedLe in chapter"),
        ] {
            preview_file(mounted(&mut app), "/Index.DD");
            click_control(&mut app, &ctx, label);
            let mv = mounted(&mut app);
            let p = mv.preview.as_ref().unwrap();
            assert!(p.view == PreviewView::Document && p.show_expanded);
            let range = p.expanded.as_ref().unwrap().as_ref().unwrap();
            assert_eq!(range.offset, offset as u64, "{label}");
            assert_eq!(range.skip_bytes, offset.to_string());
            assert_eq!(range.bytes, bytes[offset..]);
            let output = super::clipboard_tests::frame(&mut app, &ctx, vec![]);
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, eframe::egui::Shape::Text(t)
                if t.galley.text() == first_text)),
                "destination must be visible: {first_text}"
            );
        }
        click_control(&mut app, &ctx, "First");
        click_control(&mut app, &ctx, "Last");
        let p = mounted(&mut app).preview.as_ref().unwrap();
        let range = p.expanded.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(range.offset, preview::PREVIEW_BYTE_CAP as u64);
        assert_eq!(range.bytes, bytes[preview::PREVIEW_BYTE_CAP..]);
        preview_file(mounted(&mut app), "/Index.DD");
        click_control(&mut app, &ctx, "Missing");
        let mv = mounted(&mut app);
        assert_eq!(mv.selected_target().unwrap().entry.name, b"Index.DD");
        assert!(
            mv.preview
                .as_ref()
                .unwrap()
                .link_error
                .as_ref()
                .unwrap()
                .contains("Resource")
        );
    });
}

#[test]
fn stock_scoping_link_opens_the_jit_heading_in_the_expanded_glossary() {
    let Some(iso) = crate::stock_iso() else {
        return;
    };
    let mut mv =
        super::mount_image_with_mode(iso, paladin_core::iso::VOLUME_BYTE_OFFSET, true).unwrap();
    let docs = mv.img.stat("/Doc").unwrap();
    mv.current_dir_clus = docs.clus;
    mv.breadcrumbs.push(crate::state::BreadcrumbEntry {
        name: "Doc".into(),
        clus: docs.clus,
    });
    preview_file(&mut mv, "/Doc/ScopingLinkage.DD.Z");
    let mut app = PaladinApp {
        state: AppState::Mounted(Box::new(mv)),
    };
    let ctx = eframe::egui::Context::default();
    click_control(&mut app, &ctx, "JIT Compile Mode");
    let mv = mounted(&mut app);
    assert_eq!(mv.selected_target().unwrap().entry.name, b"Glossary.DD.Z");
    let p = mv.preview.as_ref().unwrap();
    assert!(p.show_expanded && p.view == PreviewView::Document);
    let range = p.expanded.as_ref().unwrap().as_ref().unwrap();
    assert!(range.offset > 0);
    assert!(range.bytes.starts_with(b"$TR,\"JIT Compile Mode\"$"));
}

#[test]
fn plain_links_search_literal_markup_and_decode_native_text() {
    with_mounted_volume(|mut mv| {
        let home = mv.img.mkdir(b"Home").unwrap();
        let target = b"first\r\n$TX,\"caf\x82\"$$LK,\"Go\",A=\"FI:Secret\"$\n";
        mv.img.add_file_in(home, b"Data.DD", target).unwrap();
        mv.img
            .add_file(
                b"Index.DD",
                b"$LK,\"Raw\",A=\"PF:~/Data.DD,secret\"$\n$LK,\"Second\",A=\"PL:~/Data.DD,2\"$",
            )
            .unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = eframe::egui::Context::default();
        for (label, suffix) in [("Raw", b"Secret\"$\n".as_slice()), ("Second", &target[7..])] {
            let mv = mounted(&mut app);
            mv.current_dir_clus = mv.img.boot().root_clus;
            mv.breadcrumbs.truncate(1);
            preview_file(mv, "/Index.DD");
            click_control(&mut app, &ctx, label);
            let mv = mounted(&mut app);
            assert_eq!(mv.current_dir_clus, home);
            let p = mv.preview.as_ref().unwrap();
            assert!(p.view == PreviewView::Text);
            assert_eq!(p.stored.bytes, suffix);
        }
        let output = super::clipboard_tests::frame(&mut app, &ctx, vec![]);
        assert!(
            output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, eframe::egui::Shape::Text(t)
            if t.galley.text().contains("caf\u{e9}")))
        );
    });
}

#[test]
fn native_plain_text_links_keep_the_character_set_across_ranges() {
    for archived in [false, true] {
        with_mounted_volume(|mut mv| {
            mv.img
                .add_file(b"Index.DD", b"$LK,\"Native\",A=\"PI:Guide.DD\"$")
                .unwrap();
            let native = b"caf\x82\n";
            if archived {
                let archive = paladin_core::compression::compress(native).unwrap();
                mv.img.add_file(b"Guide.DD.Z", &archive).unwrap();
            } else {
                mv.img.add_file(b"Guide.DD", native).unwrap();
            }
            preview_file(&mut mv, "/Index.DD");
            let mut app = PaladinApp {
                state: AppState::Mounted(Box::new(mv)),
            };
            let ctx = eframe::egui::Context::default();
            click_control(&mut app, &ctx, "Native");
            preview::load_range(mounted(&mut app), 3, 1).unwrap();
            assert!(mounted(&mut app).preview.as_ref().unwrap().view == PreviewView::Text);
            if archived {
                click_control(&mut app, &ctx, "Stored archive");
                assert!(mounted(&mut app).preview.as_ref().unwrap().view == PreviewView::Hex);
                preview::load_range(mounted(&mut app), 1, 2).unwrap();
                click_control(&mut app, &ctx, "Expanded");
                assert!(mounted(&mut app).preview.as_ref().unwrap().view == PreviewView::Text);
            }
            let output = super::clipboard_tests::frame(&mut app, &ctx, vec![]);
            assert!(output.shapes.iter().any(
                |s| matches!(&s.shape, eframe::egui::Shape::Text(t) if t.galley.text() == "é")
            ));
        });
    }
}

#[test]
fn a_read_only_document_link_requires_a_stable_reader_then_retries() {
    use super::{drag_tests::with_test_image, mount_image, mount_image_with_mode};

    with_test_image(|path| {
        let mut editor = mount_image(path.to_owned(), 0).unwrap();
        editor
            .img
            .add_file(b"Index.DD", b"$LK,\"Native\",A=\"PL:Guide.DD,2\"$")
            .unwrap();
        editor.img.add_file(b"Guide.DD", b"first\nsecond").unwrap();
        drop(editor);
        let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
        preview_file(&mut mv, "/Index.DD");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = eframe::egui::Context::default();
        let editor = mount_image(path.to_owned(), 0).unwrap();
        click_control(&mut app, &ctx, "Native");
        let preview = mounted(&mut app).preview.as_ref().unwrap();
        assert_eq!(preview.entry.name, b"Index.DD");
        assert!(preview.link_error.is_some());
        drop(editor);
        click_control(&mut app, &ctx, "Native");
        let preview = mounted(&mut app).preview.as_ref().unwrap();
        assert_eq!(preview.entry.name, b"Guide.DD");
        assert_eq!(preview.stored.bytes, b"second");
        assert!(preview.link_error.is_none());
    });
}
