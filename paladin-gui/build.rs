use std::{env, io, path::PathBuf, process::Command};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=assets/paladin.ico");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return Ok(());
    }
    let mut resource = winresource::WindowsResource::new();
    resource
        .set("ProductName", "Paladin")
        .set("FileDescription", "Paladin RedSea filesystem browser")
        .set("OriginalFilename", "paladin.exe");
    if cfg!(windows) && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        // Run type from OUT_DIR so windres never passes it a path with spaces.
        println!("cargo:rerun-if-env-changed=WINDRES");
        let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        let icon = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/paladin.ico");
        let out = dir.join("paladin-res.o");
        resource
            .set_icon(icon)
            .write_resource_file(dir.join("paladin.rc"))?;
        let mut windres = Command::new(env::var_os("WINDRES").unwrap_or_else(|| "windres".into()));
        match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("x86") => windres.arg("--target=pe-i386"),
            Ok("x86_64") => windres.arg("--target=pe-x86-64"),
            _ => &mut windres,
        };
        let status = windres
            .current_dir(&dir)
            .args([
                "--preprocessor=cmd.exe /d /c type",
                "--input",
                "paladin.rc",
                "--output-format=coff",
                "--output",
                "paladin-res.o",
            ])
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!("windres exited with {status}")));
        }
        println!("cargo:rustc-link-arg-bin=paladin={}", out.display());
        Ok(())
    } else {
        resource
            .set_icon("assets/paladin.ico")
            .compile_for("paladin")
    }
}
