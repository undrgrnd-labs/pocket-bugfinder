//! The hunt as it happens: what each hunter says, the tools it calls, and
//! what goes on the board, one line each. Everything is appended to
//! `stream.log` in the run directory (follow it with `tail -f`); with `live`,
//! the talk and the board (not the tool calls) are printed too, colored per
//! hunter when stdout is a terminal.
//!
//! The same moments go to `events.jsonl` as structured events (a
//! [`crate::watch::Event`] per line: who, when, which tool on which path, which
//! board post), for `pocket-bugfinder watch` to show the hunt live or replay it.

use std::fs::File;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
  /// The model's own words between tool calls.
  Talk,
  /// A tool call, summarized.
  Tool,
  /// A board post: a note, a finding, a review.
  Post,
  /// A headline the hunter chose to give: `IDEA: …`, `CONFIRMED: …`.
  Checkpoint,
}

#[derive(Debug, Clone)]
pub struct Stream {
  inner: Arc<Mutex<Inner>>,
}

#[derive(Debug)]
struct Inner {
  log: File,
  events: File,
  live: bool,
  color: bool,
  began: Instant,
}

/// Longest line printed live; the log keeps whole lines.
const LIVE_WIDTH: usize = 400;

impl Stream {
  /// Writes `path` (the readable log) and `events.jsonl` next to it.
  pub fn create(path: &Path, live: bool) -> std::io::Result<Self> {
    let mut events = File::create(path.with_file_name("events.jsonl"))?;
    // The clock every event's `ms` counts from, for a watcher following live.
    let unix_ms = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |since| since.as_millis() as u64);
    writeln!(
      events,
      "{}",
      json!({ "ms": 0, "kind": "start", "unix_ms": unix_ms })
    )?;
    Ok(Self {
      inner: Arc::new(Mutex::new(Inner {
        log: File::create(path)?,
        events,
        live,
        color: std::io::stdout().is_terminal(),
        began: Instant::now(),
      })),
    })
  }

  /// Appends a structured event for `author` (`hunter-<n>`) to `events.jsonl`:
  /// `event` is an object with at least a `kind`; `ms` and `hunter` are added.
  pub fn event(&self, author: &str, mut event: Value) {
    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
    event["ms"] = json!(inner.began.elapsed().as_millis() as u64);
    if let Some(n) = author
      .strip_prefix("hunter-")
      .and_then(|n| n.parse::<usize>().ok())
    {
      event["hunter"] = json!(n);
    }
    let _ = writeln!(inner.events, "{event}");
    let _ = inner.events.flush();
  }

  pub fn emit(&self, author: &str, kind: Kind, text: &str) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
      return;
    }
    let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
    let at = inner.began.elapsed().as_secs_f64();
    let marker = match kind {
      Kind::Talk => "says",
      Kind::Tool => "runs",
      Kind::Post => "posts",
      Kind::Checkpoint => "**",
    };
    let _ = writeln!(inner.log, "{at:7.1}s {author:>10} {marker:>5}: {text}");
    let _ = inner.log.flush();
    if !inner.live || kind == Kind::Tool {
      return;
    }
    let shown: String = if text.chars().count() > LIVE_WIDTH {
      text.chars().take(LIVE_WIDTH).chain("…".chars()).collect()
    } else {
      text
    };
    let line = if inner.color {
      // A stable color per hunter, from its number; posts in bold.
      let n: usize = author
        .rsplit('-')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
      let color = [31, 32, 33, 34, 35, 36, 91, 92, 93, 94, 95, 96][n % 12];
      match kind {
        // Headlines stand out: the whole line in the hunter's color, bold.
        Kind::Checkpoint => {
          format!("\x1b[2m{at:7.1}s\x1b[0m \x1b[1;{color}m{author:>10} ▶ {shown}\x1b[0m")
        }
        Kind::Post => {
          format!("\x1b[2m{at:7.1}s\x1b[0m \x1b[1;{color}m{author:>10}\x1b[0m {shown}")
        }
        _ => format!("\x1b[2m{at:7.1}s\x1b[0m \x1b[{color}m{author:>10}\x1b[0m {shown}"),
      }
    } else {
      match kind {
        Kind::Checkpoint => format!("{at:7.1}s {author:>10} ▶ {shown}"),
        _ => format!("{at:7.1}s {author:>10} {marker}: {shown}"),
      }
    };
    println!("{line}");
  }
}
