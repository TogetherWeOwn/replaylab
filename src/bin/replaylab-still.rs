//! Double-click companion for one local snapshot. No Steam screenshot keys,
//! desktop capture, model, network, or game input.
#[path = "../still.rs"]
mod still;
fn main() -> anyhow::Result<()> {
    let base = std::env::var_os("REPLAYLAB_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
                .join("ReplayLab")
        });
    std::fs::create_dir_all(&base)?;
    let result = still::Game::open().and_then(|game| still::save_local(&game, &base));
    if let Err(e) = &result {
        let mut f = tempfile::Builder::new()
            .prefix("still-error-")
            .suffix(".txt")
            .tempfile_in(&base)?;
        std::io::Write::write_all(&mut f, format!("{e:#}").as_bytes())?;
        f.keep()?;
    }
    println!("Pending local screenshot {}", result?.display());
    Ok(())
}
