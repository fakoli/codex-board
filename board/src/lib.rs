pub mod files;
pub mod isolation;
pub mod profiles;
pub mod runtime;
pub fn run() -> anyhow::Result<()> {
    println!("codex-board {}", env!("CARGO_PKG_VERSION"));
    Ok(())
}
pub mod anvil;
