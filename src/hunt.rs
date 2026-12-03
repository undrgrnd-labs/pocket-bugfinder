//! One hunt, start to finish: boot a machine per hunter, run the agents
//! side by side, then collect what each one left behind.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use pocket_abi::{Exit, SysError, SysResult};
use pocket_sandbox::{Network, Sandbox};
use pocket_vfs::Memory;
use serde_json::{Value, json};

use crate::board::{Board, Post};
use crate::cc::Compiler;
use crate::host::HuntHost;
use crate::machine::{self, Programs};
use crate::repo::{Base, Repo};
use crate::stream::{self, Stream};

/// The agent every hunter runs.
pub const AGENT: &str = include_str!("agent.js");

/// Where a hunter finds the repository.
pub const REPO: &str = "/workspace/repo";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
  /// Reproduce, fix, and prove the fix with a before-and-after check.
  #[default]
  Fix,
  /// Read the code, file findings, review the others'.
  Audit,
}

impl Mode {
  pub fn name(self) -> &'static str {
    match self {
      Self::Fix => "fix",
      Self::Audit => "audit",
    }
  }
}

/// One hunt: a repository, a bug report, and how many hunters to send.
#[derive(Debug, Clone)]
pub struct Hunt {
  pub mode: Mode,
  /// Files to start from, per hunter (hunter `n` gets `focus[n % len]`);
  /// empty, every hunter starts from the whole repository. See [`spread`].
  pub focus: Vec<Vec<String>>,
  pub repo: PathBuf,
  /// The commit to start from: a reference such as `HEAD` or `refs/heads/main`.
  pub reference: String,
  pub prompt: String,
  pub agents: usize,
  pub max_turns: usize,
  /// Print what the hunters say and post as it happens. Either way it's all
  /// in `stream.log` in the run directory, tool calls too.
  pub live: bool,
  /// Where results, logs and patches go.
  pub run_dir: PathBuf,
  /// Names this hunt's refs: `refs/bugfinder/<run_id>/hunter-<n>`.
  pub run_id: String,
}

/// What one hunter did.
#[derive(Debug, Clone)]
pub struct Hunter {
  pub id: usize,
  /// The agent's own result: turns, verified report, usage, error.
  pub result: Value,
  /// The commit its edits became, if it edited anything.
  pub commit: Option<String>,
  /// Where that commit was landed.
  pub reference: Option<String>,
  /// `git diff` from the base to that commit.
  pub patch: Option<String>,
}

impl Hunter {
  pub fn verified(&self) -> bool {
    !self.result["verified"].is_null()
  }

  pub fn cost(&self) -> f64 {
    self.result["usage"]["cost"].as_f64().unwrap_or(0.0)
  }
}

/// A hunter's machine, booted and not yet run.
struct Machine {
  sandbox: Sandbox,
  tree: Arc<Memory>,
}

fn io(what: impl std::fmt::Display, error: impl std::fmt::Display) -> SysError {
  SysError::invalid(format!("{what}: {error}"))
}

/// Runs `hunt`, giving hunter `n` the network `network(n)`.
pub fn run<N: Network + 'static>(
  hunt: &Hunt,
  mut network: impl FnMut(usize) -> N,
) -> SysResult<Vec<Hunter>> {
  let repo = Repo::open(&hunt.repo)?;
  let commit = repo.resolve(&hunt.reference)?.ok_or_else(|| {
    SysError::invalid(format!("{} has no {}", hunt.repo.display(), hunt.reference))
  })?;
  std::fs::create_dir_all(&hunt.run_dir)
    .map_err(|error| io(hunt.run_dir.display(), error))?;

  let began = Instant::now();
  let base = Base::load(&repo, &commit)?;
  let board = Board::new();
  let stream = Stream::create(&hunt.run_dir.join("stream.log"), hunt.live)
    .map_err(|error| io("stream.log", error))?;
  let programs = Programs::new();
  let compiler = Compiler::new();
  let mut machines = Vec::with_capacity(hunt.agents);
  for id in 0..hunt.agents {
    let tree = base.checkout()?;
    let host = HuntHost {
      board: board.clone(),
      author: format!("hunter-{id}"),
      compiler: compiler.clone(),
      stream: Some(stream.clone()),
    };
    let builder = Sandbox::builder()
      .mount_shared(REPO, tree.clone())
      .network(network(id))
      .host(host);
    let sandbox = machine::boot(builder, &programs)?;
    let focus = if hunt.focus.is_empty() {
      Vec::new()
    } else {
      hunt.focus[id % hunt.focus.len()].clone()
    };
    let config = json!({
      "max_turns": hunt.max_turns,
      "agents": hunt.agents,
      "mode": hunt.mode.name(),
      "focus": focus,
    });
    machine::write(
      &sandbox,
      "/workspace/prompt.md",
      hunt.prompt.as_bytes(),
      0o644,
    )?;
    machine::write(
      &sandbox,
      "/workspace/config.json",
      config.to_string().as_bytes(),
      0o644,
    )?;
    machines.push(Machine { sandbox, tree });
  }
  let booted = format!(
    "Booted {} hunters on {} at {} in {:.2?}",
    machines.len(),
    hunt.repo.display(),
    &commit[..12.min(commit.len())],
    began.elapsed()
  );
  stream.emit("host", stream::Kind::Talk, &booted);
  if hunt.live {
    println!("{booted}");
  }

  let runs: Vec<_> = machines
    .iter()
    .enumerate()
    .map(|(id, machine)| {
      let root = machine.sandbox.root();
      std::thread::Builder::new()
        .name(format!("hunter-{id}"))
        .spawn(move || machine::javascript(&root, AGENT))
        .map_err(|error| io(format!("starting hunter-{id}"), error))
    })
    .collect::<SysResult<_>>()?;

  let mut hunters = Vec::with_capacity(machines.len());
  for (id, (machine, run)) in machines.iter().zip(runs).enumerate() {
    let exit = run
      .join()
      .unwrap_or_else(|_| Err("the hunter's thread panicked".to_owned()));
    let hunter = collect(hunt, &base, &stream, id, machine, exit)?;
    hunters.push(hunter);
  }

  write(&hunt.run_dir.join("board.md"), board.markdown())?;
  if hunt.mode == Mode::Audit {
    write(&hunt.run_dir.join("findings.md"), findings(&board))?;
  }
  let summary: Vec<Value> = hunters
    .iter()
    .map(|hunter| {
      json!({
        "id": hunter.id,
        "result": hunter.result,
        "commit": hunter.commit,
        "reference": hunter.reference,
      })
    })
    .collect();
  write(
    &hunt.run_dir.join("results.json"),
    serde_json::to_string_pretty(&summary).unwrap_or_default(),
  )?;
  Ok(hunters)
}

fn write(path: &Path, contents: impl AsRef<[u8]>) -> SysResult<()> {
  std::fs::write(path, contents).map_err(|error| io(path.display(), error))
}

/// What the agent returned: the JSON of its last expression, or why it
/// didn't get that far.
fn outcome(exit: Result<Exit, String>) -> Value {
  match exit {
    Ok(Exit::Done(output)) => serde_json::from_str::<Value>(&output)
      .ok()
      .and_then(|value| match value {
        Value::String(text) => serde_json::from_str(&text).ok(),
        other => Some(other),
      })
      .unwrap_or_else(|| json!({ "raw": output })),
    Ok(Exit::Failed(message)) | Err(message) => {
      json!({ "failed": message.chars().take(500).collect::<String>() })
    }
  }
}

/// Saves hunter `id`'s traces to the run directory, and its edits as a
/// commit, landed and written out as a patch.
fn collect(
  hunt: &Hunt,
  base: &Base,
  stream: &Stream,
  id: usize,
  machine: &Machine,
  exit: Result<Exit, String>,
) -> SysResult<Hunter> {
  let result = outcome(exit);
  // The agent says when it ends; one that died never got to.
  let failure = result["failed"].as_str().or(result["raw"].as_str());
  stream.event(
    &format!("hunter-{id}"),
    json!({
      "kind": "exit",
      "text": failure.map_or(String::new(), |text| text.chars().take(300).collect()),
    }),
  );
  for (inside, outside) in [
    ("log.md", "md"),
    ("trace.jsonl", "trace.jsonl"),
    ("messages.json", "messages.json"),
  ] {
    if let Ok(bytes) = machine.sandbox.read_file(&format!("/workspace/{inside}")) {
      write(&hunt.run_dir.join(format!("hunter-{id}.{outside}")), bytes)?;
    }
  }

  let summary = result["verified"]["summary"]
    .as_str()
    .unwrap_or("edits from a bug hunt");
  let message = format!("hunter-{id}: {summary}\n\nBug hunt {}.\n", hunt.run_id);
  let mut hunter = Hunter {
    id,
    result,
    commit: None,
    reference: None,
    patch: None,
  };
  if let Some(commit) = base.commit(&machine.tree, &message)? {
    let repo = base.repo();
    let reference = format!("refs/bugfinder/{}/hunter-{id}", hunt.run_id);
    repo.land(&commit, &reference)?;
    let patch = repo.diff(base.commit_id(), &commit)?;
    write(&hunt.run_dir.join(format!("hunter-{id}.patch")), &patch)?;
    hunter.commit = Some(commit);
    hunter.reference = Some(reference);
    hunter.patch = Some(patch);
  }
  Ok(hunter)
}

/// Every finding on the board with its reviews, the most confirmed first.
pub fn findings(board: &Board) -> String {
  let posts = board.posts();
  let tagged = |post: &Post, tag: &str| post.tags.iter().any(|t| t == tag);
  let mut found: Vec<(i64, String)> = posts
    .iter()
    .filter(|post| tagged(post, "finding"))
    .map(|finding| {
      let label = format!("#{}", finding.id);
      let reviews: Vec<&Post> = posts
        .iter()
        .filter(|post| tagged(post, "review") && post.tags.contains(&label))
        .collect();
      let count = |verdict: &str| {
        reviews
          .iter()
          .filter(|review| tagged(review, verdict))
          .count()
      };
      let (confirm, refute, unsure) = (count("confirm"), count("refute"), count("unsure"));
      let mut text = format!(
        "## {label} by {} ({}): {confirm} confirm, {refute} refute, {unsure} unsure\n\n{}\n",
        finding.author,
        finding.tags.get(1).map_or("?", String::as_str),
        finding.text
      );
      for review in reviews {
        text.push_str(&format!("\n- {}: {}\n", review.author, review.text));
      }
      let score = i64::try_from(confirm).unwrap_or(i64::MAX)
        - i64::try_from(refute).unwrap_or(i64::MAX);
      (score, text)
    })
    .collect();
  found.sort_by_key(|(score, _)| -score);
  let mut out = format!("# Findings ({})\n", found.len());
  for (_, text) in found {
    out.push('\n');
    out.push_str(&text);
  }
  out
}

/// Whether `path` looks like source code worth starting from, by its
/// extension.
fn is_source(path: &str) -> bool {
  const EXTENSIONS: &[&str] = &[
    "c", "h", "cc", "cpp", "cxx", "hh", "hpp", "rs", "go", "py", "js", "mjs", "ts",
    "tsx", "jsx", "java", "kt", "swift", "rb", "php", "cs", "m", "mm", "scala", "zig",
    "sh",
  ];
  path.rsplit_once('.').is_some_and(|(stem, extension)| {
    !stem.ends_with('/') && EXTENSIONS.contains(&extension)
  })
}

/// Deals the source files under `dirs` (at `reference`) out to `agents`
/// hunters, biggest first, so each starts somewhere different: a hunter gets
/// one or more files, and if there are fewer files than hunters, files are
/// shared.
pub fn spread(
  repo: &Path,
  reference: &str,
  dirs: &[String],
  agents: usize,
) -> SysResult<Vec<Vec<String>>> {
  let mut files: Vec<(u64, String)> = Repo::open(repo)?
    .files(reference, dirs)?
    .into_iter()
    .filter(|(path, _)| is_source(path))
    .map(|(path, (_, size))| (size, path))
    .collect();
  if files.is_empty() || agents == 0 {
    return Ok(Vec::new());
  }
  files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
  let mut groups = vec![Vec::new(); agents.min(files.len())];
  let width = groups.len();
  // Snake order keeps the groups' sizes close.
  for (i, (_, path)) in files.into_iter().enumerate() {
    let (round, slot) = (i / width, i % width);
    let slot = if round % 2 == 0 {
      slot
    } else {
      width - 1 - slot
    };
    groups[slot].push(path);
  }
  Ok(groups)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn source_files_are_known_by_extension() {
    for path in [
      "src/a.c",
      "include/a.h",
      "lib.rs",
      "pkg/x.go",
      "app/main.py",
      "web/app.tsx",
    ] {
      assert!(is_source(path), "{path}");
    }
    for path in ["README.md", "Makefile", "logo.png", "src/.c", "data.json"] {
      assert!(!is_source(path), "{path}");
    }
  }

  #[test]
  fn findings_rank_by_reviews() {
    let board = Board::new();
    board.post("hunter-0", "weak", vec!["finding".into(), "low".into()]);
    board.post("hunter-1", "strong", vec!["finding".into(), "high".into()]);
    board.post(
      "hunter-2",
      "yes",
      vec!["review".into(), "#2".into(), "confirm".into()],
    );
    board.post(
      "hunter-2",
      "no",
      vec!["review".into(), "#1".into(), "refute".into()],
    );
    let text = findings(&board);
    assert!(text.starts_with("# Findings (2)\n"), "{text}");
    let strong = text
      .find("## #2 by hunter-1 (high): 1 confirm")
      .expect(&text);
    let weak = text
      .find("## #1 by hunter-0 (low): 0 confirm, 1 refute")
      .expect(&text);
    assert!(strong < weak, "{text}");
    assert!(text.contains("- hunter-2: yes"), "{text}");
  }

  #[test]
  fn outcomes_unwrap_a_json_string() {
    assert_eq!(
      outcome(Ok(Exit::Done(r#""{\"turns\":3}""#.to_owned()))),
      json!({ "turns": 3 })
    );
    assert_eq!(
      outcome(Ok(Exit::Done("not json".to_owned()))),
      json!({ "raw": "not json" })
    );
    assert_eq!(outcome(Err("boom".to_owned())), json!({ "failed": "boom" }));
  }
}
