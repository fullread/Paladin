//! A saved recipe resolves paths beside the recipe and reads the current project on every build.

#[path = "support/stock_iso.rs"]
mod stock_iso;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use paladin_core::RedSeaImage;
use paladin_core::iso::{BootRecipe, VOLUME_BYTE_OFFSET, create_data_iso};

fn cli(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_paladinfs"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

#[test]
fn saves_portable_paths_and_rejects_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("Project");
    fs::create_dir(&project).unwrap();
    let template = dir.path().join("source.iso");
    fs::write(&template, b"input").unwrap();
    let path = dir.path().join("Build.json");
    let recipe = BootRecipe::new(template.clone(), Some(64), project, "/Home/Project".into());
    recipe.save(&path).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["template"], "source.iso");
    assert_eq!(saved["project_folder"], "Project");
    assert_eq!(
        BootRecipe::load(&path)
            .unwrap()
            .template
            .canonicalize()
            .unwrap(),
        template.canonicalize().unwrap()
    );
    assert!(recipe.save(&template).is_err());
    assert_eq!(fs::read(template).unwrap(), b"input");
    fs::write(&path, br#"{"template":"source.iso","project_folder":"Project","destination":"/Home/Project","typo":1}"#).unwrap();
    assert!(BootRecipe::load(&path).is_err());
}

#[test]
fn nested_inputs_use_forward_slashes_and_move_with_the_recipe() {
    let work = tempfile::tempdir().unwrap();
    let base = work.path().join("original");
    let template = base.join("media").join("TOS_Distro.ISO");
    let project = base.join("src").join("Example project");
    fs::create_dir_all(template.parent().unwrap()).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(&template, b"source").unwrap();
    fs::write(project.join("Main.HC"), b"payload").unwrap();
    let path = base.join("build.json");
    BootRecipe::new(template, Some(20), project, "/Home/Example".into())
        .save(&path)
        .unwrap();

    // Compare the JSON strings directly. Path equality on Windows accepts both separators.
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["template"], "media/TOS_Distro.ISO");
    assert_eq!(saved["project_folder"], "src/Example project");

    let moved = work.path().join("moved");
    fs::rename(base, &moved).unwrap();
    let recipe = BootRecipe::load(&moved.join("build.json")).unwrap();
    assert_eq!(fs::read(recipe.template).unwrap(), b"source");
    assert_eq!(
        fs::read(recipe.project_folder.join("Main.HC")).unwrap(),
        b"payload"
    );
}

#[test]
fn resaving_backslashes_preserves_the_native_meaning_of_each_path() {
    let work = tempfile::tempdir().unwrap();
    let base = work.path();
    let path = base.join("build.json");
    // A legacy Windows recipe can also describe literal Unix filenames.
    fs::write(
        &path,
        br#"{"template":"media\\base.iso","project_folder":"src\\app","destination":"/App"}"#,
    )
    .unwrap();
    let template = base.join(r"media\base.iso");
    let project = base.join(r"src\app");
    fs::create_dir_all(template.parent().unwrap()).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(&template, b"source").unwrap();
    let recipe = BootRecipe::load(&path).unwrap();
    recipe.save(&path).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    if cfg!(windows) {
        assert_eq!(saved["template"], "media/base.iso");
        assert_eq!(saved["project_folder"], "src/app");
    } else {
        assert_eq!(saved["template"], r"media\base.iso");
        assert_eq!(saved["project_folder"], r"src\app");
    }
}

#[test]
fn external_template_keeps_its_native_absolute_path_and_project_root_uses_dot() {
    let work = tempfile::tempdir().unwrap();
    let project = work.path().join("project");
    fs::create_dir(&project).unwrap();
    let template = work.path().join("template.iso");
    fs::write(&template, b"source").unwrap();
    let path = project.join("build.json");
    BootRecipe::new(template.clone(), None, project, "/App".into())
        .save(&path)
        .unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        saved["template"],
        template.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(saved["project_folder"], ".");
}

#[test]
fn replace_preserves_project_sources_and_rebuilds_a_bootable_output() {
    let Some(native) = stock_iso::path(false) else {
        return;
    };
    let work = tempfile::tempdir().unwrap();
    let project = work.path().join("payload");
    fs::create_dir_all(project.join("src")).unwrap();
    let main = project.join("src/Main.HC");
    fs::write(&main, b"version one").unwrap();
    let data_iso = project.join("data.iso");
    create_data_iso(&data_iso, 1).unwrap();
    let original_iso = fs::read(&data_iso).unwrap();
    BootRecipe::new(native, Some(32), project, "/Home/App".into())
        .save(&work.path().join("build.json"))
        .unwrap();
    let replace = |output| {
        cli(
            work.path(),
            &["build-iso", "build.json", output, "--replace"],
        )
    };

    fs::hard_link(&main, work.path().join("source-alias")).unwrap();
    for (output, original) in [
        ("payload/src/Main.HC", b"version one".as_slice()),
        ("source-alias", b"version one".as_slice()),
        ("payload/data.iso", original_iso.as_slice()),
    ] {
        let result = replace(output);
        assert!(!result.status.success(), "replaced project source {output}");
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(message.contains("bootable TempleOS ISO"), "{message}");
        assert!(fs::read(work.path().join(output)).unwrap() == original);
    }

    let external = "payload-old.iso";
    fs::write(work.path().join(external), b"previous output").unwrap();
    let replaced = replace(external);
    assert!(
        replaced.status.success(),
        "{}",
        String::from_utf8_lossy(&replaced.stderr)
    );
    let file = fs::File::open(work.path().join(external)).unwrap();
    let mut image = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap();
    assert_eq!(image.open("/Home/App/src/Main.HC").unwrap(), b"version one");

    let output = "payload/result.disc";
    let first = cli(work.path(), &["build-iso", "build.json", output]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    fs::write(&main, b"version two").unwrap();
    let rebuilt = replace(output);
    assert!(
        rebuilt.status.success(),
        "{}",
        String::from_utf8_lossy(&rebuilt.stderr)
    );
    let file = fs::File::open(work.path().join(output)).unwrap();
    let mut image = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap();
    assert_eq!(image.open("/Home/App/src/Main.HC").unwrap(), b"version two");
    assert!(image.open("/Home/App/data.iso").unwrap() == original_iso);
    assert!(image.stat("/Home/App/result.disc").is_err());
    drop(image);

    let mut recipe = BootRecipe::load(&work.path().join("build.json")).unwrap();
    let source = fs::File::open(&data_iso).unwrap();
    let mut mounted = RedSeaImage::mount(source, VOLUME_BYTE_OFFSET).unwrap();
    recipe.protect_mounted_image(&mut mounted).unwrap();
    fs::write(&main, b"version three").unwrap();
    recipe.build(&work.path().join(output), true).unwrap();
    let file = fs::File::open(work.path().join(output)).unwrap();
    let mut rebuilt = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap();
    assert_eq!(
        rebuilt.open("/Home/App/src/Main.HC").unwrap(),
        b"version three"
    );
    assert!(fs::read(data_iso).unwrap() == original_iso);
}

#[test]
fn rebuilds_with_current_folder_and_keeps_the_previous_output_on_failure() {
    let Some(native) = stock_iso::path(false) else {
        return;
    };
    let work = tempfile::tempdir().unwrap();
    let base = work.path().join("workspace with spaces");
    let project = base.join("payload");
    fs::create_dir_all(project.join("sub")).unwrap();
    fs::copy(native, base.join("template.iso")).unwrap();
    fs::write(project.join("sub/app.HC"), b"version one").unwrap();
    let recipe_name = "workspace with spaces/build.json";
    let output_name = "workspace with spaces/payload/result.iso";
    fs::write(work.path().join(recipe_name), br#"{"template":"template.iso","capacity_mib":32,"project_folder":"payload","destination":"/Home/MyProject"}"#).unwrap();
    let make = |replace| {
        let mut args = vec!["build-iso", recipe_name, output_name, "--json"];
        if replace {
            args.push("--replace");
        }
        cli(work.path(), &args)
    };
    let check = |expected: &[u8]| {
        let file = fs::File::open(work.path().join(output_name)).unwrap();
        let mut image = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap();
        assert_eq!(image.open("/Home/MyProject/sub/app.HC").unwrap(), expected);
        let project = image.stat("/Home/MyProject").unwrap();
        let names: Vec<_> = image
            .read_dir(project.clus)
            .unwrap()
            .into_iter()
            .filter(|e| e.name != b"..")
            .map(|e| e.name)
            .collect();
        assert_eq!(names, [b"sub".to_vec()]);
    };
    let first = make(false);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&first.stdout).unwrap()["kind"],
        "bootable"
    );
    check(b"version one");
    assert!(!make(false).status.success());
    fs::write(project.join("sub/app.HC"), b"new from host").unwrap();
    let second = make(true);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    check(b"new from host");
    fs::create_dir(project.join(".invalid")).unwrap();
    assert!(!make(true).status.success());
    check(b"new from host");
    for protected in ["workspace with spaces/template.iso", recipe_name] {
        assert!(
            !cli(
                work.path(),
                &["build-iso", recipe_name, protected, "--replace"]
            )
            .status
            .success()
        );
    }
}

#[test]
fn redirected_root_cannot_publish_a_recipe_into_the_wrong_directory() {
    let Some(stock) = stock_iso::path(false) else {
        return;
    };
    let work = tempfile::tempdir().unwrap();
    let template = work.path().join("template.iso");
    paladin_core::iso::create_bootable_iso_with_capacity(&stock, &template, 20).unwrap();
    let project = work.path().join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("marker"), b"project contents").unwrap();
    let recipe = BootRecipe::new(template.clone(), None, project, "/Import".into());
    let previous = work.path().join("previous.iso");
    recipe.build(&previous, false).unwrap();
    let file = fs::File::open(&previous).unwrap();
    let mut healthy = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap();
    assert_eq!(healthy.open("/Import/marker").unwrap(), b"project contents");
    drop(healthy);
    let previous_bytes = fs::read(&previous).unwrap();

    let file = fs::File::options()
        .read(true)
        .write(true)
        .open(&template)
        .unwrap();
    let mut image = RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).unwrap();
    let root = image.boot().root_clus;
    let home = image.stat("/Home").unwrap().clus;
    let mut first = image.read_sectors(root, 1).unwrap();
    first[40..48].copy_from_slice(&home.to_le_bytes());
    image.write_sectors(root, &first).unwrap();
    drop(image);

    let new_output = work.path().join("new.iso");
    for (output, replace) in [(&new_output, false), (&previous, true)] {
        let error = recipe.build(output, replace).unwrap_err();
        assert!(
            error.to_string().contains("root directory self-record"),
            "{error}"
        );
        assert!(!new_output.exists());
        assert!(fs::read(&previous).unwrap() == previous_bytes);
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 3);
    }
}
