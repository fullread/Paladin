use std::{env, io, path::PathBuf, process::Command};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=Cargo.toml");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return Ok(());
    }
    let mut resource = winresource::WindowsResource::new();
    resource
        .set("ProductName", "Paladin")
        .set("FileDescription", "Paladin RedSea command-line tools")
        .set("OriginalFilename", "paladinfs.exe");
    if !cfg!(windows) || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        return resource.compile_for("paladinfs");
    }

    // The version resource needs no C macros. Native GNU builds can use
    // windres with binutils alone, as for the GUI.
    println!("cargo:rerun-if-env-changed=WINDRES");
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let object = dir.join("paladinfs-res.o");
    resource.write_resource_file(dir.join("paladinfs.rc"))?;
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
            "paladinfs.rc",
            "--output-format=coff",
            "--output",
            "paladinfs-res.o",
        ])
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("windres exited with {status}")));
    }
    println!("cargo:rustc-link-arg-bin=paladinfs={}", object.display());
    Ok(())
}
