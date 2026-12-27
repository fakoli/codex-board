pub mod files;
pub fn run() -> anyhow::Result<()> {
    println!("codex-board {}", env!("CARGO_PKG_VERSION"));
    Ok(())
}
