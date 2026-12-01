//! A fleet of LLM bug hunters on one git repository, built on pocket.
//!
//! Each hunter is a pocket sandbox ([`machine`]) with the repository mounted
//! at `/workspace/repo` (a copy of one commit's tree, shared between hunters
//! until one writes: [`repo`]), a C compiler ([`cc`]), the bug report, and a
//! model reachable only through `fetch`. The agent (`src/agent.js`) explores
//! with find/grep-style tools, reproduces the bug by building and running
//! code, fixes it, and proves the fix with a check that fails before and
//! passes after. Hunters share a message [`board`]: they post findings and
//! read or search the others'.
//!
//! Afterwards each hunter's edits become a git commit on top of the base,
//! landed at `refs/bugfinder/<run>/hunter-<n>` in the repository, and written
//! out as a patch.
//!
//! In [`Mode::Audit`], for code that can't be built here (a kernel), there's
//! no fix to verify: hunters file findings on the board and review each
//! other's, and `findings.md` collects them with their reviews.
//!
//! Every hunter's whole trace is kept in the run directory: `hunter-<n>.md`
//! (readable, clipped), `hunter-<n>.trace.jsonl` (every reply, tool call and
//! full result, as it happened) and `hunter-<n>.messages.json` (the
//! conversation), next to `board.md`, `results.json`, the patches, and the
//! [`stream`] that [`watch`] shows.

pub mod board;
pub mod cc;
pub mod host;
pub mod hunt;
pub mod machine;
pub mod repo;
pub mod stream;
pub mod watch;

pub use board::{Board, Post};
pub use hunt::{Hunt, Hunter, Mode, findings, run, spread};
pub use stream::Stream;
