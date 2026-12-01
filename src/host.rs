//! The tools a hunter's machine can call on the host: the shared board, the
//! narration that feeds the hunt's [`Stream`], and the compiler's
//! [`FINALIZE`]. One [`HuntHost`] per machine, so posts are signed with the
//! hunter's name.

use pocket_abi::{Effect, SysError, ToolDescriptor};
use pocket_sandbox::{Caller, Host};
use pocket_vfs::Op;
use serde_json::{Value, json};

use crate::board::{Board, Post};
use crate::cc::{Compiler, FINALIZE};
use crate::stream::{Kind, Stream};

pub const POST: &str = "board.post";
pub const READ: &str = "board.read";
pub const SEARCH: &str = "board.search";
/// The hunter narrating itself for the [`Stream`]:
/// `{ kind: "talk" | "tool" | "checkpoint" | "end", text, turn?, tool?, path? }`.
pub const SAY: &str = "hunt.say";

/// Most posts one read or search returns.
const MAX_LIMIT: usize = 50;

/// One machine's host.
#[derive(Debug, Clone)]
pub struct HuntHost {
  pub board: Board,
  /// Who the posts are by: `hunter-<n>`.
  pub author: String,
  pub compiler: Compiler,
  pub stream: Option<Stream>,
}

fn descriptor(name: &str, description: &str, effect: Effect) -> ToolDescriptor {
  ToolDescriptor {
    name: name.to_owned(),
    description: description.to_owned(),
    input_schema: json!({ "type": "object" }),
    output_schema: json!({ "type": "object" }),
    effects: vec![effect],
    default_effect: effect,
  }
}

fn limit(arguments: &Value) -> usize {
  arguments["limit"]
    .as_u64()
    .map_or(20, |limit| usize::try_from(limit).unwrap_or(MAX_LIMIT))
    .clamp(1, MAX_LIMIT)
}

fn index(arguments: &Value, field: &str) -> usize {
  arguments[field]
    .as_u64()
    .and_then(|value| usize::try_from(value).ok())
    .unwrap_or(0)
}

impl HuntHost {
  fn post(&self, arguments: &Value) -> Op<Value> {
    let Some(text) = arguments["text"]
      .as_str()
      .filter(|text| !text.trim().is_empty())
    else {
      return Op::err(SysError::invalid("board.post needs { text }"));
    };
    let tags: Vec<String> = arguments["tags"]
      .as_array()
      .into_iter()
      .flatten()
      .filter_map(|tag| tag.as_str().map(str::to_owned))
      .collect();
    let id = self.board.post(&self.author, text, tags.clone());
    if let Some(stream) = &self.stream {
      let label = if tags.is_empty() {
        String::new()
      } else {
        format!(" [{}]", tags.join(", "))
      };
      stream.emit(&self.author, Kind::Post, &format!("#{id}{label} {text}"));
      stream.event(
        &self.author,
        json!({ "kind": "post", "id": id, "tags": tags, "text": text }),
      );
    }
    Op::ok(json!({ "id": id }))
  }

  fn read(&self, arguments: &Value) -> Value {
    if arguments["id"].is_u64() {
      let posts: Vec<Post> = self.board.get(index(arguments, "id")).into_iter().collect();
      return json!({ "posts": posts, "latest": self.board.len(), "skipped": 0 });
    }
    let exclude = arguments["others_only"]
      .as_bool()
      .unwrap_or(false)
      .then_some(self.author.as_str());
    let (posts, skipped) =
      self
        .board
        .read(index(arguments, "after"), limit(arguments), exclude);
    json!({ "posts": posts, "latest": self.board.len(), "skipped": skipped })
  }

  fn say(&self, arguments: &Value) {
    let (Some(stream), Some(text)) = (&self.stream, arguments["text"].as_str()) else {
      return;
    };
    let (kind, label) = match arguments["kind"].as_str() {
      Some("tool") => (Kind::Tool, "tool"),
      Some("checkpoint") => (Kind::Checkpoint, "checkpoint"),
      Some("end") => (Kind::Talk, "end"),
      _ => (Kind::Talk, "talk"),
    };
    stream.emit(&self.author, kind, text);
    // The turn prefix (`t12 `) is for the log; the event has the turn.
    let text = text
      .split_once(' ')
      .filter(|(turn, _)| turn.starts_with('t'))
      .map_or(text, |(_, rest)| rest);
    let mut event = json!({ "kind": label, "text": text });
    for field in ["turn", "tool", "path"] {
      if !arguments[field].is_null() {
        event[field] = arguments[field].clone();
      }
    }
    stream.event(&self.author, event);
  }
}

impl Host for HuntHost {
  fn tools(&self) -> Vec<ToolDescriptor> {
    vec![
      Compiler::descriptor(),
      descriptor(
        POST,
        "Post to the hunt's shared board: { text, tags? }",
        Effect::Immediate { idempotent: false },
      ),
      descriptor(
        READ,
        "Posts after id `after`, oldest first: { after?, limit?, others_only? }, or just post `id`",
        Effect::LIVE_READ,
      ),
      descriptor(
        SEARCH,
        "Posts matching every word of `query`, newest first: { query, author?, limit? }",
        Effect::LIVE_READ,
      ),
      descriptor(
        SAY,
        "Narrate for the hunt's live stream: { kind: talk | tool | checkpoint, text }",
        Effect::Immediate { idempotent: true },
      ),
    ]
  }

  fn call(
    &self,
    _caller: &Caller,
    name: &str,
    arguments: Value,
    _effect: Effect,
  ) -> Op<Value> {
    match name {
      FINALIZE => self.compiler.call(&arguments),
      POST => self.post(&arguments),
      READ => Op::ok(self.read(&arguments)),
      SEARCH => {
        let query = arguments["query"].as_str().unwrap_or("");
        let author = arguments["author"].as_str();
        Op::ok(json!({ "posts": self.board.search(query, author, limit(&arguments)) }))
      }
      SAY => {
        self.say(&arguments);
        Op::ok(json!({}))
      }
      _ => Op::err(SysError::not_found(format!("tool {name}"))),
    }
  }
}
