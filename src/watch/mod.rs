//! Watching a hunt: live as it runs, or replayed afterwards, in the terminal.
//!
//! A hunt writes `events.jsonl` to its run directory as it goes (see
//! [`crate::Stream`]): one [`Event`] per line, for each thing a hunter says,
//! each tool it calls and on which path, and each board post. A [`Source`]
//! reads that file, following it while the hunt is still running, or rebuilds
//! the same events from the hunters' `trace.jsonl` files for a run from before
//! there was one. A [`Model`] folds the events up to a moment into what the
//! screen shows: where every hunter is in the file tree, what's on the board,
//! which files have findings. [`ui`] draws it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod ui;

/// One moment of a hunt, as `events.jsonl` has it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Event {
  /// Milliseconds since the hunt began.
  pub ms: u64,
  /// `start` (first line: `unix_ms` is when the clock began), `talk`,
  /// `checkpoint`, `tool`, `post`, `end` (the agent finished) or `exit` (its
  /// machine stopped; `text` says why if it failed).
  pub kind: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub hunter: Option<usize>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub turn: Option<u64>,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub text: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub tool: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub path: Option<String>,
  /// A post's board id.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub id: Option<usize>,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub tags: Vec<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub unix_ms: Option<u64>,
}

/// What `hunt.json` in the run directory says about the hunt, if it's there.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Meta {
  #[serde(default)]
  pub prompt: String,
  #[serde(default)]
  pub model: String,
  #[serde(default)]
  pub mode: String,
  #[serde(default)]
  pub agents: usize,
  #[serde(default)]
  pub repo: String,
  /// The files each hunter was dealt to start from (`--spread`).
  #[serde(default)]
  pub focus: Vec<Vec<String>>,
}

/// A run directory's events, read once or followed as they're written.
#[derive(Debug)]
pub struct Source {
  pub dir: PathBuf,
  pub meta: Meta,
  pub events: Vec<Event>,
  /// Wall-clock milliseconds when the hunt's clock began, if known.
  pub started: Option<u64>,
  /// The hunt is over (`results.json` is written), or this is a rebuilt replay.
  pub finished: bool,
  /// Following `events.jsonl` (else replaying a run rebuilt from traces).
  pub following: bool,
  offset: u64,
  partial: String,
}

impl Source {
  /// Opens `dir`: its `events.jsonl` when it has one (or will: a hunt that is
  /// just starting), else the events rebuilt from its `hunter-*.trace.jsonl`.
  pub fn open(dir: &Path) -> std::io::Result<Self> {
    let mut source = Self {
      dir: dir.to_owned(),
      meta: std::fs::read(dir.join("hunt.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default(),
      events: Vec::new(),
      started: None,
      finished: false,
      following: true,
      offset: 0,
      partial: String::new(),
    };
    if !dir.join("events.jsonl").exists() && has_traces(dir) {
      source.events = from_traces(dir)?;
      source.following = false;
      source.finished = true;
      if source.meta.agents == 0 {
        source.meta.agents = source
          .events
          .iter()
          .filter_map(|event| event.hunter)
          .collect::<BTreeSet<_>>()
          .len();
      }
    } else {
      source.poll();
    }
    Ok(source)
  }

  /// Reads whatever was appended since the last poll; true if anything was.
  pub fn poll(&mut self) -> bool {
    if !self.following {
      return false;
    }
    if self.meta.agents == 0
      && let Some(meta) = std::fs::read(self.dir.join("hunt.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
      self.meta = meta;
    }
    let before = self.events.len();
    if let Ok(mut file) = File::open(self.dir.join("events.jsonl"))
      && file.seek(SeekFrom::Start(self.offset)).is_ok()
    {
      let mut bytes = Vec::new();
      if file.read_to_end(&mut bytes).is_ok() {
        self.offset += bytes.len() as u64;
        self.partial.push_str(&String::from_utf8_lossy(&bytes));
        // Only whole lines: the last may still be being written.
        let mut rest = String::new();
        if !self.partial.ends_with('\n') {
          let cut = self.partial.rfind('\n').map_or(0, |at| at + 1);
          rest = self.partial.split_off(cut);
        }
        for line in std::mem::take(&mut self.partial).lines() {
          let Ok(event) = serde_json::from_str::<Event>(line) else {
            continue;
          };
          if event.kind == "start" {
            self.started = event.unix_ms;
            continue;
          }
          self.events.push(event);
        }
        self.partial = rest;
      }
    }
    // Writers append in clock order, near enough; keep it exact.
    if self.events.len() > before {
      let from = before.saturating_sub(64);
      self.events[from..].sort_by_key(|event| event.ms);
    }
    if !self.finished && self.dir.join("results.json").exists() {
      self.finished = true;
    }
    self.events.len() > before
  }

  /// How far the hunt has got, in its own milliseconds: now, while it runs.
  pub fn now_ms(&self) -> u64 {
    let last = self.events.last().map_or(0, |event| event.ms);
    match self.started {
      Some(started) if !self.finished => unix_ms().saturating_sub(started).max(last),
      _ => last,
    }
  }
}

fn unix_ms() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map_or(0, |since| since.as_millis() as u64)
}

fn has_traces(dir: &Path) -> bool {
  std::fs::read_dir(dir).is_ok_and(|entries| {
    entries.flatten().any(|entry| {
      entry
        .file_name()
        .to_string_lossy()
        .ends_with(".trace.jsonl")
    })
  })
}

fn number(text: &str, after: &str) -> Option<usize> {
  let at = text.find(after)? + after.len();
  let digits: String = text[at..]
    .chars()
    .take_while(char::is_ascii_digit)
    .collect();
  digits.parse().ok()
}

/// A trace's turn: its reply, its tool calls, and a failed model call.
type Turn<'a> = (Option<&'a Value>, Vec<&'a Value>, Option<&'a Value>);

/// The events of a run from before `events.jsonl`, rebuilt from each
/// hunter's trace. A trace times a turn's reply and when each tool call
/// returned, so a turn's calls are spread out over the turn.
pub fn from_traces(dir: &Path) -> std::io::Result<Vec<Event>> {
  let mut events = Vec::new();
  for entry in std::fs::read_dir(dir)?.flatten() {
    let name = entry.file_name().to_string_lossy().into_owned();
    let Some(hunter) = name
      .strip_prefix("hunter-")
      .and_then(|rest| rest.strip_suffix(".trace.jsonl"))
      .and_then(|n| n.parse::<usize>().ok())
    else {
      continue;
    };
    let text = std::fs::read_to_string(entry.path())?;
    let lines: Vec<Value> = text
      .lines()
      .filter_map(|line| serde_json::from_str(line).ok())
      .collect();
    let ms = |line: &Value| line["ms"].as_u64().unwrap_or(0);
    let end = lines.iter().map(ms).max().unwrap_or(0);
    // Turn -> (its reply, its tool calls).
    let mut turns: BTreeMap<u64, Turn<'_>> = BTreeMap::new();
    for line in &lines {
      let turn = turns.entry(line["turn"].as_u64().unwrap_or(0)).or_default();
      match line["event"].as_str() {
        Some("reply") => turn.0 = Some(line),
        Some("tool") => turn.1.push(line),
        Some("error") => turn.2 = Some(line),
        Some("end") => events.push(Event {
          ms: ms(line),
          kind: "end".into(),
          hunter: Some(hunter),
          text: format!("{} turns", line["turns"]),
          ..Event::default()
        }),
        _ => {}
      }
    }
    let replies: Vec<(u64, u64)> = turns
      .iter()
      .filter_map(|(turn, (reply, _, _))| reply.map(|reply| (*turn, ms(reply))))
      .collect();
    for (&turn, (reply, tools, error)) in &turns {
      let base = Event {
        hunter: Some(hunter),
        turn: Some(turn),
        ..Event::default()
      };
      if let Some(error) = error {
        let message = error["error"].as_str().unwrap_or("").chars().take(200);
        events.push(Event {
          ms: ms(error),
          kind: "talk".into(),
          text: format!("(model call failed: {})", message.collect::<String>()),
          ..base.clone()
        });
      }
      let Some(start) = reply.map(ms).or_else(|| tools.first().map(|tool| ms(tool)))
      else {
        continue;
      };
      let next = replies
        .iter()
        .find(|(other, _)| *other > turn)
        .map_or(end, |(_, at)| *at);
      if let Some(content) = reply
        .and_then(|reply| reply["message"]["content"].as_str())
        .map(str::trim)
        .filter(|content| !content.is_empty())
      {
        events.push(Event {
          ms: start,
          kind: "talk".into(),
          text: content.to_owned(),
          ..base.clone()
        });
      }
      let span = next.saturating_sub(start);
      for (i, tool) in tools.iter().enumerate() {
        let at = start + span * (i as u64 + 1) / (tools.len() as u64 + 1);
        let name = tool["name"].as_str().unwrap_or("");
        let input = &tool["input"];
        let result = tool["result"].as_str().unwrap_or("");
        let field = |key: &str| input[key].as_str().unwrap_or("").to_owned();
        let event = match name {
          "checkpoint" => Event {
            kind: "checkpoint".into(),
            text: format!("{}: {}", field("stage").to_uppercase(), field("summary")),
            ..base.clone()
          },
          "post_note" => Event {
            kind: "post".into(),
            id: number(result, "#"),
            tags: input["tags"]
              .as_array()
              .into_iter()
              .flatten()
              .filter_map(|tag| tag.as_str().map(str::to_owned))
              .collect(),
            text: field("text"),
            ..base.clone()
          },
          "report_finding" => Event {
            kind: "post".into(),
            id: number(result, "#"),
            tags: vec!["finding".into(), field("confidence")],
            text: format!(
              "FINDING: {}\nLocation: {}\nScenario: {}\nImpact: {}",
              field("title"),
              field("location"),
              field("scenario"),
              field("impact")
            ),
            ..base.clone()
          },
          "review_finding" => {
            let target = input["id"].as_u64().unwrap_or(0);
            let verdict = field("verdict");
            Event {
              kind: "post".into(),
              id: number(result, "#"),
              tags: vec!["review".into(), format!("#{target}"), verdict.clone()],
              text: format!("REVIEW of #{target} ({verdict}): {}", field("reasoning")),
              ..base.clone()
            }
          }
          _ => Event {
            kind: "tool".into(),
            tool: Some(name.to_owned()),
            path: input["path"].as_str().map(str::to_owned),
            text: format!(
              "{name} {}",
              input.to_string().chars().take(200).collect::<String>()
            ),
            ..base.clone()
          },
        };
        // A post that didn't make it to the board (an error) has no id.
        if event.kind == "post" && event.id.is_none() {
          continue;
        }
        events.push(Event { ms: at, ..event });
      }
    }
  }
  events.sort_by_key(|event| event.ms);
  Ok(events)
}

/// A path as the tree has it: relative to the repository, `""` for its root.
pub fn normalize(path: &str) -> String {
  let path = path.trim();
  let path = path
    .strip_prefix("/workspace/repo")
    .map_or(path, |rest| rest);
  if path.starts_with("/workspace") {
    // Scratch files and such: outside the tree, so at its root.
    return String::new();
  }
  let mut parts = Vec::new();
  for part in path.split('/') {
    match part {
      "" | "." => {}
      ".." => {
        parts.pop();
      }
      part => parts.push(part),
    }
  }
  parts.join("/")
}

/// What a hunter is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
  Starting,
  Thinking,
  Reading,
  Grepping,
  Listing,
  Board,
  Building,
  Posting,
  Done,
}

impl Doing {
  pub fn label(self) -> &'static str {
    match self {
      Self::Starting => "boot",
      Self::Thinking => "think",
      Self::Reading => "read",
      Self::Grepping => "grep",
      Self::Listing => "list",
      Self::Board => "board",
      Self::Building => "build",
      Self::Posting => "post",
      Self::Done => "done",
    }
  }
}

/// What a hunter just said on the board, shown by its tag for a while.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bubble {
  /// Filed a finding.
  Finding,
  Confirm,
  Refute,
  Unsure,
  Note,
  Verified,
}

impl Bubble {
  pub fn glyph(self) -> &'static str {
    match self {
      Self::Finding => "!",
      Self::Confirm => "✓",
      Self::Refute => "✗",
      Self::Unsure => "?",
      Self::Note => "…",
      Self::Verified => "★",
    }
  }
}

#[derive(Debug, Clone)]
pub struct HunterView {
  pub id: usize,
  /// The path it's at (`""`: the root).
  pub at: String,
  pub doing: Doing,
  pub turn: u64,
  pub bubble: Option<(Bubble, u64)>,
  /// When it ended, and why if it failed.
  pub ended: Option<(u64, String)>,
  pub reads: usize,
  pub calls: usize,
  pub posts: usize,
  /// Its latest headline or words.
  pub said: String,
  pub last_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct PathStat {
  pub file: bool,
  pub reads: usize,
  pub visits: usize,
  pub last_ms: u64,
}

#[derive(Debug, Clone)]
pub struct Post {
  pub id: usize,
  pub hunter: Option<usize>,
  pub ms: u64,
  pub tags: Vec<String>,
  pub text: String,
}

#[derive(Debug, Clone)]
pub struct Finding {
  pub id: usize,
  pub hunter: Option<usize>,
  pub ms: u64,
  /// The file it's in, and where in it.
  pub path: String,
  pub location: String,
  pub title: String,
  pub confidence: String,
  /// (who, verdict), in order.
  pub reviews: Vec<(Option<usize>, String)>,
}

#[derive(Debug, Clone)]
pub struct Said {
  pub ms: u64,
  pub hunter: Option<usize>,
  pub headline: bool,
  pub text: String,
}

/// Everything on screen at one moment: the events up to it, folded.
#[derive(Debug, Clone, Default)]
pub struct Model {
  /// Events applied so far, and the moment they reach.
  pub applied: usize,
  pub ms: u64,
  pub hunters: BTreeMap<usize, HunterView>,
  /// Every path the tree shows.
  pub paths: BTreeMap<String, PathStat>,
  pub posts: Vec<Post>,
  pub findings: BTreeMap<usize, Finding>,
  /// The latest words and headlines, oldest first.
  pub said: VecDeque<Said>,
  pub reads: usize,
  pub greps: usize,
  pub lists: usize,
  pub calls: usize,
  /// The tree's shape changed since [`Model::take_dirty`].
  dirty: bool,
}

/// Most lines of talk kept.
const SAID: usize = 400;

impl Model {
  pub fn new(meta: &Meta) -> Self {
    let mut model = Self {
      dirty: true,
      ..Self::default()
    };
    model.paths.insert(String::new(), PathStat::default());
    for file in meta.focus.iter().flatten() {
      model.touch(&normalize(file), true);
    }
    for id in 0..meta.agents {
      model.hunter(id);
    }
    model
  }

  pub fn take_dirty(&mut self) -> bool {
    std::mem::take(&mut self.dirty)
  }

  fn hunter(&mut self, id: usize) -> &mut HunterView {
    self.hunters.entry(id).or_insert_with(|| HunterView {
      id,
      at: String::new(),
      doing: Doing::Starting,
      turn: 0,
      bubble: None,
      ended: None,
      reads: 0,
      calls: 0,
      posts: 0,
      said: String::new(),
      last_ms: 0,
    })
  }

  /// Adds `path` (and its directories) to the tree.
  fn touch(&mut self, path: &str, file: bool) {
    if !self.paths.contains_key(path) {
      self.dirty = true;
      let mut dir = path;
      while let Some((parent, _)) = dir.rsplit_once('/') {
        self.paths.entry(parent.to_owned()).or_default();
        dir = parent;
      }
      self.paths.insert(
        path.to_owned(),
        PathStat {
          file,
          ..PathStat::default()
        },
      );
    } else if file && !path.is_empty() {
      let stat = self.paths.get_mut(path).expect("present");
      if !stat.file {
        stat.file = true;
        self.dirty = true;
      }
    }
  }

  /// Whether `path` names a file, for a tool that takes either.
  fn is_file(&self, path: &str) -> bool {
    if let Some(stat) = self.paths.get(path) {
      return stat.file;
    }
    let prefix = format!("{path}/");
    if self
      .paths
      .range(prefix.clone()..)
      .next()
      .is_some_and(|(p, _)| p.starts_with(&prefix))
    {
      return false;
    }
    path
      .rsplit('/')
      .next()
      .is_some_and(|name| name.contains('.') && !name.starts_with('.'))
  }

  fn say(&mut self, ms: u64, hunter: Option<usize>, headline: bool, text: &str) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
      return;
    }
    if let Some(id) = hunter {
      self.hunter(id).said = text.clone();
    }
    self.said.push_back(Said {
      ms,
      hunter,
      headline,
      text,
    });
    while self.said.len() > SAID {
      self.said.pop_front();
    }
  }

  /// Applies the events from `events` this model hasn't seen, up to `ms`.
  pub fn advance(&mut self, events: &[Event], ms: u64) {
    while let Some(event) = events.get(self.applied) {
      if event.ms > ms {
        break;
      }
      self.apply(event);
      self.applied += 1;
    }
    self.ms = ms;
  }

  fn apply(&mut self, event: &Event) {
    let ms = event.ms;
    if let Some(id) = event.hunter {
      let hunter = self.hunter(id);
      hunter.last_ms = ms;
      if let Some(turn) = event.turn {
        hunter.turn = hunter.turn.max(turn);
      }
    }
    match event.kind.as_str() {
      "talk" => {
        if let Some(id) = event.hunter {
          let hunter = self.hunter(id);
          if hunter.ended.is_none() {
            hunter.doing = Doing::Thinking;
          }
        }
        self.say(ms, event.hunter, false, &event.text);
      }
      "checkpoint" => self.say(ms, event.hunter, true, &event.text),
      "tool" => self.tool(event),
      "post" => self.post(event),
      "end" | "exit" => {
        let Some(id) = event.hunter else { return };
        let failed = (event.kind == "exit").then(|| event.text.clone());
        let hunter = self.hunter(id);
        match &mut hunter.ended {
          Some((_, why)) => {
            if let Some(failed) = failed.filter(|text| !text.is_empty()) {
              *why = failed;
            }
          }
          None => {
            hunter.ended = Some((ms, failed.unwrap_or_default()));
            hunter.doing = Doing::Done;
          }
        }
      }
      _ => {}
    }
  }

  fn tool(&mut self, event: &Event) {
    let Some(id) = event.hunter else { return };
    let name = event.tool.clone().unwrap_or_default();
    let path = event.path.as_deref().map(normalize);
    self.calls += 1;
    let doing = match name.as_str() {
      "read_file" => Doing::Reading,
      "grep" => Doing::Grepping,
      "list_files" => Doing::Listing,
      "read_board" | "search_board" => Doing::Board,
      "compile" | "run" | "exec" | "check" | "write_file" | "edit_file" => {
        Doing::Building
      }
      "finish" | "report" => Doing::Posting,
      _ => Doing::Thinking,
    };
    match doing {
      Doing::Reading => self.reads += 1,
      Doing::Grepping => self.greps += 1,
      Doing::Listing => self.lists += 1,
      _ => {}
    }
    let mut at = None;
    if let Some(path) = path {
      let file = match doing {
        Doing::Reading => true,
        Doing::Listing => false,
        _ => self.is_file(&path),
      };
      self.touch(&path, file);
      let stat = self.paths.get_mut(&path).expect("touched");
      stat.visits += 1;
      stat.last_ms = event.ms;
      if doing == Doing::Reading {
        stat.reads += 1;
      }
      at = Some(path);
    } else if matches!(doing, Doing::Grepping | Doing::Listing) {
      at = Some(String::new());
    }
    let hunter = self.hunter(id);
    hunter.calls += 1;
    if doing == Doing::Reading {
      hunter.reads += 1;
    }
    if let Some(at) = at {
      hunter.at = at;
    }
    if hunter.ended.is_none() {
      hunter.doing = doing;
    }
  }

  fn post(&mut self, event: &Event) {
    let Some(id) = event.id else { return };
    let tags = event.tags.clone();
    let has = |tag: &str| tags.iter().any(|t| t == tag);
    let bubble = if has("finding") {
      Bubble::Finding
    } else if has("review") {
      if has("confirm") {
        Bubble::Confirm
      } else if has("refute") {
        Bubble::Refute
      } else {
        Bubble::Unsure
      }
    } else if has("verified") {
      Bubble::Verified
    } else {
      Bubble::Note
    };
    if has("finding") {
      let line = |label: &str| {
        event
          .text
          .lines()
          .find_map(|line| line.strip_prefix(label))
          .unwrap_or("")
          .trim()
          .to_owned()
      };
      let location = line("Location:");
      let file = location
        .split([':', ' ', ','])
        .next()
        .unwrap_or("")
        .trim_matches(['(', ')', '`']);
      let path = normalize(file);
      if !path.is_empty() {
        self.touch(&path, true);
      }
      let confidence = tags
        .iter()
        .find(|tag| matches!(tag.as_str(), "low" | "medium" | "high"))
        .cloned()
        .unwrap_or_default();
      self.findings.insert(
        id,
        Finding {
          id,
          hunter: event.hunter,
          ms: event.ms,
          path,
          location,
          // Models sometimes leave the title out; the impact says what's wrong.
          title: Some(line("FINDING:"))
            .filter(|title| !title.is_empty() && title != "undefined")
            .unwrap_or_else(|| line("Impact:")),
          confidence,
          reviews: Vec::new(),
        },
      );
    } else if has("review") {
      let target = tags
        .iter()
        .find_map(|tag| tag.strip_prefix('#')?.parse().ok());
      let verdict = tags
        .iter()
        .find(|tag| matches!(tag.as_str(), "confirm" | "refute" | "unsure"))
        .cloned()
        .unwrap_or_default();
      if let Some(finding) = target.and_then(|target| self.findings.get_mut(&target)) {
        finding.reviews.push((event.hunter, verdict));
      }
      // The reviewer goes to look at the finding's file.
      if let (Some(id), Some(path)) = (
        event.hunter,
        target
          .and_then(|target: usize| self.findings.get(&target))
          .map(|finding| finding.path.clone()),
      ) {
        self.hunter(id).at = path;
      }
    }
    if let Some(hunter) = event.hunter {
      let view = self.hunter(hunter);
      view.posts += 1;
      view.bubble = Some((bubble, event.ms));
      if view.ended.is_none() {
        view.doing = Doing::Posting;
      }
      if bubble == Bubble::Finding
        && let Some(path) = self.findings.get(&id).map(|f| f.path.clone())
      {
        self.hunter(hunter).at = path;
      }
    }
    self.posts.push(Post {
      id,
      hunter: event.hunter,
      ms: event.ms,
      tags,
      text: event.text.clone(),
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn event(ms: u64, hunter: usize, kind: &str) -> Event {
    Event {
      ms,
      kind: kind.into(),
      hunter: Some(hunter),
      ..Event::default()
    }
  }

  #[test]
  fn a_running_hunt_is_followed_a_whole_line_at_a_time() {
    use std::io::Write;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let mut file = File::create(&path).expect("create");
    file
      .write_all(
        concat!(
          r#"{"ms":0,"kind":"start","unix_ms":5}"#,
          "\n",
          r#"{"ms":1,"kind":"ta"#
        )
        .as_bytes(),
      )
      .expect("write");
    let mut source = Source::open(dir.path()).expect("open");
    assert!(source.following && !source.finished);
    assert_eq!(source.started, Some(5));
    assert!(source.events.is_empty());
    writeln!(file, r#"lk","hunter":2,"text":"hi"}}"#).expect("write");
    assert!(source.poll());
    assert_eq!(source.events[0].text, "hi");
    assert_eq!(source.events[0].hunter, Some(2));
    assert!(!source.poll());
    std::fs::write(dir.path().join("results.json"), "[]").expect("results");
    source.poll();
    assert!(source.finished);
    assert_eq!(source.now_ms(), 1);
  }

  #[test]
  fn paths_are_relative_to_the_repository() {
    assert_eq!(normalize("/workspace/repo/fs/ext4/"), "fs/ext4");
    assert_eq!(normalize("./fs//ext4/../jbd2/a.c"), "fs/jbd2/a.c");
    assert_eq!(normalize("/workspace/repo"), "");
    assert_eq!(normalize("."), "");
    assert_eq!(normalize("/workspace/scratch/t.c"), "");
  }

  #[test]
  fn hunters_move_post_and_findings_collect_reviews() {
    let mut model = Model::new(&Meta {
      agents: 2,
      ..Meta::default()
    });
    let events = vec![
      Event {
        tool: Some("read_file".into()),
        path: Some("/workspace/repo/fs/ext4/xattr.c".into()),
        ..event(10, 0, "tool")
      },
      Event {
        tool: Some("grep".into()),
        path: Some("fs/jbd2".into()),
        ..event(20, 1, "tool")
      },
      Event {
        id: Some(1),
        tags: vec!["finding".into(), "high".into()],
        text: "FINDING: leak\nLocation: fs/ext4/xattr.c:12 (f)\nScenario: x".into(),
        ..event(30, 0, "post")
      },
      Event {
        id: Some(2),
        tags: vec!["review".into(), "#1".into(), "confirm".into()],
        text: "REVIEW of #1 (confirm): yes".into(),
        ..event(40, 1, "post")
      },
      Event {
        text: "boom".into(),
        ..event(50, 1, "exit")
      },
    ];
    model.advance(&events, 25);
    assert_eq!(model.hunters[&0].at, "fs/ext4/xattr.c");
    assert_eq!(model.hunters[&1].at, "fs/jbd2");
    assert_eq!(model.hunters[&1].doing, Doing::Grepping);
    assert!(model.paths["fs/ext4/xattr.c"].file);
    assert!(!model.paths["fs/jbd2"].file);
    assert!(model.paths.contains_key("fs"));
    model.advance(&events, 100);
    let finding = &model.findings[&1];
    assert_eq!(finding.path, "fs/ext4/xattr.c");
    assert_eq!(finding.title, "leak");
    assert_eq!(finding.reviews, vec![(Some(1), "confirm".to_owned())]);
    assert_eq!(model.hunters[&1].at, "fs/ext4/xattr.c");
    assert_eq!(model.hunters[&1].bubble, Some((Bubble::Confirm, 40)));
    assert_eq!(model.hunters[&1].ended, Some((50, "boom".to_owned())));
    assert_eq!(model.hunters[&1].doing, Doing::Done);
  }
}
