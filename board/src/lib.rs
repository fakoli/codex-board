//! Local coordination. Submission requires an independent verification receipt.
pub mod anvil;
pub mod assignment;
mod board;
mod cli;
mod dispatch;
pub mod files;
pub mod install;
pub mod isolation;
pub mod journal;
pub mod profiles;
mod rpc;
pub mod runtime;
pub mod scheduler;
pub mod timing;
pub mod verification;
mod viewer;
pub mod workers;

pub use cli::run;
