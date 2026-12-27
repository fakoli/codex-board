pub mod anvil;
pub mod files;
pub mod isolation;
pub mod journal;
pub mod profiles;
pub mod runtime;
pub mod scheduler;
pub mod timing;

pub fn run() -> anyhow::Result<()> {
    println!("codex-board {}", env!("CARGO_PKG_VERSION"));
    Ok(())
}
