use anyhow::{Result, bail};

#[path = "../../tools/archive_links.rs"]
mod archive_links;

fn main() -> Result<()> {
    let root = archive_links::workspace_root();
    let mut args = std::env::args_os().skip(1);
    let changed = match (args.next(), args.next()) {
        (None, None) => archive_links::update(root)?,
        (Some(flag), None) if flag == "--check" => {
            archive_links::check(root)?;
            0
        }
        _ => bail!("usage: cargo update-archive-links [--check]"),
    };
    if changed == 0 {
        println!("All 32 archive recognition links are current.");
    } else {
        println!("Updated {changed} of 32 archive recognition links in REDSEA-SPEC.md.");
    }
    Ok(())
}
