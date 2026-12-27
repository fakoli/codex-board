pub mod anvil;
pub mod assignment;
pub mod files;
pub mod isolation;
pub mod journal;
pub mod profiles;
mod rpc;
pub mod runtime;
pub mod scheduler;
pub mod timing;
pub mod verification;
pub mod workers;

pub fn run() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "__serve") {
        return workers::serve(&args[1..]);
    }
    println!("codex-board {}", env!("CARGO_PKG_VERSION"));
    Ok(())
}
