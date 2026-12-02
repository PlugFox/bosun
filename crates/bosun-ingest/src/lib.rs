//! Transcript ingest: discovery, tailing, rescan and reingest of each identity's transcripts,
//! and the provider parsers that turn their lines into the event model of `bosun-core` (#3,
//! #20, #21).
//!
//! - [`Ingest`] discovers one provider's transcripts in one identity's directory, tails each
//!   file from its stored offset and sends the rows of each read, with the file's new offset,
//!   to the identity's store as one batch. [`spawn`] runs it on a timer and on watch events,
//!   with live files ahead of the backfill and the backfill bounded in open files and bytes
//!   (#22).
//! - [`parse_lines`] takes every complete line of the bytes read past an offset and says where
//!   it stopped; the store folds the records with [`bosun_core::merge`].
//! - Each provider is a module ([`claude`], [`codex`], and [`stub`] for a synthetic provider)
//!   that implements [`LineParser`] and [`Provider`] and emits only the provider-neutral types
//!   of [`Record`], so a second provider adds a module, not a field.
//!   A [`LimitSample`] records what a provider reports of a window as it is being spent.
//! - [`plans`] maps each identity to its own database and transcript directories (#2, rule 4).
//!   An identity with a `codex_home` reads the rollouts under its `sessions` directory too.
//!   Interactive Codex sessions in that home are interactive windows, as are a person's
//!   Claude sessions.
#![cfg_attr(
    test,
    allow(clippy::disallowed_methods, reason = "a test's own children")
)]

mod assemble;
pub mod claude;
pub mod codex;
pub mod git;
mod identity;
mod ingest;
mod layout;
mod line;
mod meter;
mod normalise;
mod record;
mod schedule;
mod shell;
pub mod stub;
mod tail;
mod time;
mod watch;

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;

pub use assemble::Assembly;
pub use identity::{Plan, plans};
pub use ingest::{Error, Ingest, Options, Report};
pub use layout::{FileKind, Located, Provider};
pub use line::{Batch, Drift, LineParser, Outcome, ParsedLine, parse_lines, parse_lines_after};
pub use meter::Stats;
pub use normalise::{absolute, command_head, style_of};
pub use record::{
    FileTouch, LimitSample, ModelTotals, Record, SessionCheck, SessionTool, Source, ToolResult,
    TouchKind, WindowMeta,
};
pub use schedule::{Handle, spawn};
