//! Double-click companion for one local snapshot. No Steam screenshot keys,
//! desktop capture, model, network, or game input.
#[path = "../still.rs"]
mod still;
fn main() -> anyhow::Result<()> {
    let base = replaylab::home()?;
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
