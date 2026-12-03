//! A whole hunt on the sample repository, with a scripted model in place of
//! OpenRouter: the agent's tools, the compiler, the before-and-after check, the
//! git commit and the patch are all real.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use pocket_bugfinder::{Hunt, Mode, run, spread};
use pocket_sandbox::{Budget, FetchRequest, FetchResponse, Network, VmBuffer};
use pocket_vfs::Op;
use serde_json::{Value, json};

/// Answers each chat completion with the next scripted assistant message, and
/// keeps every request so the test can read the tool results the agent sent.
/// With a `gate`, the first reply waits until that other network has seen
/// that many requests, so the test can order two hunters.
#[derive(Clone)]
struct Scripted {
  replies: Arc<Mutex<VecDeque<Value>>>,
  requests: Arc<Mutex<Vec<Value>>>,
  gate: Option<(Arc<Mutex<Vec<Value>>>, usize)>,
}

impl Scripted {
  fn new(script: Vec<Value>) -> Self {
    Self {
      replies: Arc::new(Mutex::new(script.into())),
      requests: Arc::default(),
      gate: None,
    }
  }
}

impl Network for Scripted {
  fn fetch(
    &self,
    request: VmBuffer<FetchRequest>,
    budget: Budget,
  ) -> Op<VmBuffer<FetchResponse>> {
    let body: Value = serde_json::from_slice(&request.body).expect("json request");
    let first = {
      let mut requests = self.requests.lock().expect("lock");
      requests.push(body);
      requests.len() == 1
    };
    if let (true, Some((other, count))) = (first, self.gate.clone()) {
      let this = Self {
        gate: None,
        ..self.clone()
      };
      let (sender, receiver) = futures_channel::oneshot::channel();
      std::thread::spawn(move || {
        while other.lock().expect("lock").len() < count {
          std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = sender.send(this.reply());
      });
      return Op::later(
        async move { VmBuffer::new(&budget, receiver.await.expect("gate")) },
      );
    }
    match VmBuffer::new(&budget, self.reply()) {
      Ok(response) => Op::ok(response),
      Err(error) => Op::err(error),
    }
  }
}

impl Scripted {
  fn reply(&self) -> FetchResponse {
    let message = self
      .replies
      .lock()
      .expect("lock")
      .pop_front()
      .unwrap_or_else(|| json!({ "role": "assistant", "content": "out of script" }));
    let reply = json!({
      "choices": [{ "message": message }],
      "usage": { "prompt_tokens": 100, "completion_tokens": 10, "cost": 0.0 },
    });
    FetchResponse {
      status: 200,
      headers: vec![("content-type".to_owned(), "application/json".to_owned())],
      body: reply.to_string().into_bytes(),
    }
  }
}

fn calls(calls: &[(&str, Value)]) -> Value {
  let tool_calls: Vec<Value> = calls
    .iter()
    .enumerate()
    .map(|(i, (name, arguments))| {
      json!({
        "id": format!("call-{name}-{i}"),
        "type": "function",
        "function": { "name": name, "arguments": arguments.to_string() },
      })
    })
    .collect();
  json!({ "role": "assistant", "content": "", "tool_calls": tool_calls })
}

const TEST: &str = r#"#include <stdio.h>
#include <string.h>
#include "textkit.h"
int main(void) {
  char s[] = "the quick brown fox";
  reverse_words(s);
  printf("[%s]\n", s);
  return strcmp(s, "fox brown quick the") != 0;
}
"#;

fn sample_repo(dir: &Path) {
  let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/make-sample.sh");
  let status = Command::new(script)
    .arg(dir)
    .output()
    .expect("make-sample.sh");
  assert!(
    status.status.success(),
    "{}",
    String::from_utf8_lossy(&status.stderr)
  );
}

#[test]
fn a_scripted_hunter_finds_fixes_and_proves_the_bug() {
  let scratch = tempfile::tempdir().expect("tempdir");
  let repo = scratch.path().join("textkit");
  sample_repo(&repo);

  let build = json!({ "argv": ["cc", "-I", "include", "-o", "/workspace/scratch/t",
                               "/workspace/scratch/t.c", "src/words.c"] });
  let test = json!({ "argv": ["/workspace/scratch/t"] });
  let script = vec![
    calls(&[
      ("grep", json!({ "pattern": "reverse_words", "glob": "*.c" })),
      ("list_files", json!({ "glob": "*.h" })),
      ("read_file", json!({ "path": "src/words.c" })),
    ]),
    calls(&[
      (
        "write_file",
        json!({ "path": "/workspace/scratch/t.c", "content": TEST }),
      ),
      ("run", build.clone()),
      ("run", test.clone()),
    ]),
    calls(&[(
      "edit_file",
      json!({
        "path": "src/words.c",
        "old_text": "      start = i + 1;\n    }\n  }\n",
        "new_text": "      start = i + 1;\n    }\n  }\n  reverse_range(s, start, n - 1);\n",
      }),
    )]),
    calls(&[
      (
        "post_note",
        json!({ "text": "repro: reverse_words leaves the last word backwards", "tags": ["repro", "src/words.c"] }),
      ),
      ("search_board", json!({ "query": "WORDS.C repro" })),
      ("search_board", json!({ "query": "nothing like this" })),
      ("read_board", json!({})),
      (
        "checkpoint",
        json!({ "stage": "confirmed", "summary": "last word never flipped back\nsecond line dropped" }),
      ),
      // A build into the repository, which must not reach the patch.
      (
        "run",
        json!({ "argv": ["cc", "-I", "include", "-o", "textkit", "src/main.c", "src/words.c", "src/intervals.c"] }),
      ),
    ]),
    calls(&[(
      "report",
      json!({
        "summary": "reverse_words never un-reverses the last word",
        "root_cause": "src/words.c: the loop only reverses a word when it reaches a space",
        "check": [build, test],
      }),
    )]),
  ];
  let network = Scripted::new(script);

  let hunt = Hunt {
    mode: Mode::Fix,
    focus: Vec::new(),
    repo: repo.clone(),
    reference: "HEAD".to_owned(),
    prompt: "Figure out why it can't reverse the strings".to_owned(),
    agents: 1,
    live: false,
    max_turns: 10,
    run_dir: scratch.path().join("run"),
    run_id: "test".to_owned(),
  };
  let hunters = run(&hunt, |_| network.clone()).expect("hunt");
  let hunter = &hunters[0];
  let requests = network.requests.lock().expect("lock");
  let tool_results: Vec<String> = requests.last().expect("requests")["messages"]
    .as_array()
    .expect("messages")
    .iter()
    .filter(|message| message["role"] == "tool")
    .map(|message| message["content"].as_str().unwrap_or("").to_owned())
    .collect();

  // grep, list_files and read_file saw the repository.
  assert!(
    tool_results[0].contains("src/words.c:"),
    "grep: {}",
    tool_results[0]
  );
  assert!(
    tool_results[0].contains("src/main.c:"),
    "grep: {}",
    tool_results[0]
  );
  assert!(
    tool_results[1].contains("include/textkit.h"),
    "list: {}",
    tool_results[1]
  );
  assert!(
    tool_results[2].contains("void reverse_words"),
    "read: {}",
    tool_results[2]
  );
  // The test built in the machine and showed the bug: the last word stays backwards.
  assert!(
    tool_results[4].contains("exit 0"),
    "cc: {}",
    tool_results[4]
  );
  assert!(
    tool_results[5].contains("[fox brown quick eht]")
      && tool_results[5].contains("exit 1"),
    "test: {}",
    tool_results[5]
  );
  // The board kept the note, and search and read found it.
  assert_eq!(tool_results[7], "posted #1");
  assert!(
    tool_results[8].contains("#1 hunter-0 [repro, src/words.c]: repro:"),
    "search: {}",
    tool_results[8]
  );
  assert_eq!(tool_results[9], "(no matches)");
  assert!(
    tool_results[10].contains("#1 hunter-0"),
    "read: {}",
    tool_results[10]
  );
  // Once accepted, the hunter told the board.
  let board =
    std::fs::read_to_string(scratch.path().join("run/board.md")).expect("board.md");
  assert!(
    board.contains("## #2 hunter-0") && board.contains("Verified fix: reverse_words"),
    "board: {board}"
  );
  // The whole trace was kept: every tool result in full, and the conversation.
  let run_dir = scratch.path().join("run");
  let trace =
    std::fs::read_to_string(run_dir.join("hunter-0.trace.jsonl")).expect("trace");
  let events: Vec<Value> = trace
    .lines()
    .map(|line| serde_json::from_str(line).expect("trace line"))
    .collect();
  assert_eq!(events.iter().filter(|e| e["event"] == "reply").count(), 5);
  assert_eq!(events.iter().filter(|e| e["event"] == "tool").count(), 14);
  assert_eq!(events.last().expect("events")["event"], "end");
  let messages: Value = serde_json::from_str(
    &std::fs::read_to_string(run_dir.join("hunter-0.messages.json")).expect("messages"),
  )
  .expect("messages json");
  assert_eq!(messages[0]["role"], "system");
  // The stream got the narration: every tool call, and the board post.
  let stream = std::fs::read_to_string(run_dir.join("stream.log")).expect("stream.log");
  // Each announcement shows once: post_note and checkpoint get no "runs" line.
  assert_eq!(stream.matches(" runs: ").count(), 12, "{stream}");
  assert_eq!(
    stream.matches("CONFIRMED: last word").count(),
    1,
    "{stream}"
  );
  assert_eq!(
    stream.matches("repro: reverse_words").count(),
    1,
    "{stream}"
  );
  assert!(
    stream.contains("hunter-0    **: t4 CONFIRMED: last word never flipped back\n"),
    "{stream}"
  );
  assert_eq!(hunter.result["checkpoints"][0]["stage"], "confirmed");
  assert!(
    stream.contains(
      "hunter-0  runs: t1 grep {\"glob\":\"*.c\",\"pattern\":\"reverse_words\"}"
    ),
    "{stream}"
  );
  assert!(
    stream.contains("hunter-0 posts: #1 [repro, src/words.c] repro: reverse_words"),
    "{stream}"
  );
  // The report was accepted (so the agent stopped without telling the model).
  assert!(hunter.verified(), "result: {}", hunter.result);
  let patch = hunter.patch.as_deref().expect("a patch");
  assert!(
    patch.contains("+  reverse_range(s, start, n - 1);"),
    "patch: {patch}"
  );
  // The fix landed as a commit in the repository, readable with plain git.
  let shown = Command::new("git")
    .arg("-C")
    .arg(&repo)
    .args(["show", "refs/bugfinder/test/hunter-0:src/words.c"])
    .output()
    .expect("git show");
  assert!(
    String::from_utf8_lossy(&shown.stdout).contains("reverse_range(s, start, n - 1);")
  );
  // Scratch files and build outputs stayed out of the repository.
  assert!(
    tool_results[12].contains("exit 0"),
    "build: {}",
    tool_results[12]
  );
  assert!(!patch.contains("scratch"), "patch: {patch}");
  assert!(!patch.contains("b/textkit"), "patch: {patch}");
  assert_eq!(hunter.result["swept"], json!(["textkit"]));
}

#[test]
fn a_rejected_report_leaves_builds_from_the_fixed_tree() {
  let scratch = tempfile::tempdir().expect("tempdir");
  let repo = scratch.path().join("textkit");
  sample_repo(&repo);

  // A check that passes either way: the program exits 0 whatever it prints.
  // Unfixed, "ab c" comes out "c ba"; fixed, "c ab".
  let build = json!({ "argv": ["cc", "-I", "include", "-o", "/workspace/scratch/textkit",
                               "src/main.c", "src/words.c", "src/intervals.c"] });
  let reverse = json!({ "argv": ["/workspace/scratch/textkit", "reverse", "ab", "c"] });
  let script = vec![
    calls(&[(
      "edit_file",
      json!({
        "path": "src/words.c",
        "old_text": "      start = i + 1;\n    }\n  }\n",
        "new_text": "      start = i + 1;\n    }\n  }\n  reverse_range(s, start, n - 1);\n",
      }),
    )]),
    calls(&[(
      "report",
      json!({ "summary": "s", "root_cause": "r", "check": [build, reverse.clone()] }),
    )]),
    // Without building again, the program it runs must be its fix.
    calls(&[("run", reverse)]),
  ];
  let network = Scripted::new(script);
  let hunt = Hunt {
    mode: Mode::Fix,
    focus: Vec::new(),
    repo,
    reference: "HEAD".to_owned(),
    prompt: "Figure out why it can't reverse the strings".to_owned(),
    agents: 1,
    live: false,
    max_turns: 10,
    run_dir: scratch.path().join("run"),
    run_id: "test".to_owned(),
  };
  let hunters = run(&hunt, |_| network.clone()).expect("hunt");
  assert!(!hunters[0].verified(), "result: {}", hunters[0].result);

  let requests = network.requests.lock().expect("lock");
  let tool_results: Vec<String> = requests.last().expect("requests")["messages"]
    .as_array()
    .expect("messages")
    .iter()
    .filter(|message| message["role"] == "tool")
    .map(|message| message["content"].as_str().unwrap_or("").to_owned())
    .collect();
  assert!(
    tool_results[1].starts_with("rejected: the check also passes")
      && tool_results[1].contains("stdout:\nc ba\n"),
    "report: {}",
    tool_results[1]
  );
  assert!(
    tool_results[2].contains("stdout:\nc ab\n"),
    "run: {}",
    tool_results[2]
  );
}

#[test]
fn auditors_are_told_as_their_turns_run_out() {
  let scratch = tempfile::tempdir().expect("tempdir");
  let repo = scratch.path().join("textkit");
  sample_repo(&repo);

  // Hunters that only ever read, each with a script of its own.
  let networks: Vec<Scripted> = (0..3)
    .map(|_| {
      Scripted::new(
        (0..30)
          .map(|_| calls(&[("read_file", json!({ "path": "src/words.c" }))]))
          .collect(),
      )
    })
    .collect();
  let hunt = Hunt {
    mode: Mode::Audit,
    focus: Vec::new(),
    repo,
    reference: "HEAD".to_owned(),
    prompt: "Find a bug".to_owned(),
    agents: 3,
    live: false,
    max_turns: 30,
    run_dir: scratch.path().join("run"),
    run_id: "test".to_owned(),
  };
  run(&hunt, |id| networks[id].clone()).expect("hunt");

  let requests = networks[0].requests.lock().expect("lock");
  let messages = requests.last().expect("requests")["messages"]
    .as_array()
    .expect("messages")
    .clone();
  assert!(
    messages[0]["content"]
      .as_str()
      .expect("system")
      .contains("2 other hunters audit the same code"),
    "{}",
    messages[0]["content"]
  );
  // Which turn each note came after: its count of assistant replies so far.
  let after = |needle: &str| -> Vec<usize> {
    let mut replies = 0;
    let mut turns = Vec::new();
    for message in &messages {
      if message["role"] == "assistant" {
        replies += 1;
      } else if message["role"] == "user"
        && message["content"]
          .as_str()
          .is_some_and(|text| text.starts_with(needle))
      {
        turns.push(replies);
      }
    }
    turns
  };
  // Every 10 turns a count; at halfway (15 of 30) the nudge to decide; with
  // 10 left the hurry.
  assert_eq!(after("20 turns left (10 of 30 used)."), vec![10]);
  assert_eq!(after("15 turns left (15 of 30 used). Halfway"), vec![15]);
  assert_eq!(after("10 turns left (20 of 30 used). Hurry up"), vec![20]);
  assert_eq!(after("turns left").len(), 0);
  let notes = messages
    .iter()
    .filter(|m| {
      m["role"] == "user"
        && m["content"]
          .as_str()
          .is_some_and(|t| t.contains(" turns left ("))
    })
    .count();
  assert_eq!(notes, 3);
}

#[test]
fn a_hunter_sees_what_another_posted_between_turns() {
  let scratch = tempfile::tempdir().expect("tempdir");
  let repo = scratch.path().join("textkit");
  sample_repo(&repo);

  let poster = Scripted::new(vec![calls(&[(
    "post_note",
    json!({ "text": "the bug is at the end of reverse_words in src/words.c", "tags": ["suspect"] }),
  )])]);
  // The reader's first reply waits for the poster's second request, which it
  // only sends once its post is on the board.
  let reader = Scripted {
    gate: Some((Arc::clone(&poster.requests), 2)),
    ..Scripted::new(vec![calls(&[(
      "read_file",
      json!({ "path": "README.md" }),
    )])])
  };

  let hunt = Hunt {
    mode: Mode::Fix,
    focus: Vec::new(),
    repo,
    reference: "HEAD".to_owned(),
    prompt: "Figure out why it can't reverse the strings".to_owned(),
    agents: 2,
    live: false,
    max_turns: 2,
    run_dir: scratch.path().join("run"),
    run_id: "board".to_owned(),
  };
  let networks = [poster.clone(), reader.clone()];
  run(&hunt, |id| networks[id].clone()).expect("hunt");

  // The reader's next request carries the poster's note, signed and tagged.
  let requests = reader.requests.lock().expect("lock");
  let messages = requests[1]["messages"].as_array().expect("messages");
  let shown = messages.last().expect("a message");
  assert_eq!(shown["role"], "user");
  assert_eq!(
    shown["content"],
    "New on the board:\n#1 hunter-0 [suspect]: the bug is at the end of reverse_words in src/words.c"
  );
  // The poster isn't shown its own post.
  let poster_requests = poster.requests.lock().expect("lock");
  assert!(
    !poster_requests[1].to_string().contains("New on the board"),
    "{}",
    poster_requests[1]
  );
}

#[test]
fn auditors_file_findings_and_review_each_other() {
  let scratch = tempfile::tempdir().expect("tempdir");
  let repo = scratch.path().join("textkit");
  sample_repo(&repo);

  // The biggest file first, dealt out in snake order.
  let focus = spread(&repo, "HEAD", &["src".to_owned()], 2).expect("spread");
  assert_eq!(focus.len(), 2);
  assert_eq!(focus.iter().map(Vec::len).sum::<usize>(), 3);
  assert_eq!(
    spread(&repo, "HEAD", &["src".to_owned()], 9)
      .expect("spread")
      .len(),
    3
  );

  let filer = Scripted::new(vec![
    calls(&[(
      "report_finding",
      json!({
        "title": "reverse_words leaves the last word backwards",
        "location": "src/words.c:26 reverse_words",
        "scenario": "reverse_words(\"a bc\") gives \"cb a\"",
        "impact": "wrong output",
        "confidence": "high",
      }),
    )]),
    calls(&[("finish", json!({ "notes": "filed one" }))]),
  ]);
  let reviewer = Scripted {
    gate: Some((Arc::clone(&filer.requests), 2)),
    ..Scripted::new(vec![
      calls(&[("read_file", json!({ "path": "src/words.c" }))]),
      calls(&[
        (
          "review_finding",
          json!({ "id": 1, "verdict": "confirm", "reasoning": "the loop only reverses at spaces (words.c:20)" }),
        ),
        (
          "review_finding",
          json!({ "id": 7, "verdict": "refute", "reasoning": "x" }),
        ),
        ("finish", json!({})),
      ]),
    ])
  };

  let hunt = Hunt {
    mode: Mode::Audit,
    focus,
    repo,
    reference: "HEAD".to_owned(),
    prompt: "Find a bug that corrupts output.".to_owned(),
    agents: 2,
    live: false,
    max_turns: 5,
    run_dir: scratch.path().join("run"),
    run_id: "audit".to_owned(),
  };
  let networks = [filer.clone(), reviewer.clone()];
  let hunters = run(&hunt, |id| networks[id].clone()).expect("hunt");

  // Each was given its own starting files and the audit tools, not report.
  let first = &filer.requests.lock().expect("lock")[0];
  assert!(
    first["messages"][1]["content"]
      .as_str()
      .expect("task")
      .contains("Your area: start with src/")
  );
  let names: Vec<&str> = first["tools"]
    .as_array()
    .expect("tools")
    .iter()
    .filter_map(|tool| tool["function"]["name"].as_str())
    .collect();
  assert!(names.contains(&"report_finding") && names.contains(&"finish"));
  assert!(!names.contains(&"report"));

  assert_eq!(hunters[0].result["findings"][0]["id"], 1);
  assert_eq!(hunters[0].result["finished"], "filed one");
  assert_eq!(hunters[1].result["finished"], "");
  // The reviewer was told it can't review what isn't a finding.
  let trace = std::fs::read_to_string(scratch.path().join("run/hunter-1.trace.jsonl"))
    .expect("trace");
  assert!(trace.contains("error: post #7 is not a finding"), "{trace}");

  // A watcher sees the same hunt in events.jsonl: who read what, the finding
  // with its review, and both hunters ending.
  let source =
    pocket_bugfinder::watch::Source::open(&scratch.path().join("run")).expect("events");
  assert!(source.started.is_some() && source.finished);
  let mut model = pocket_bugfinder::watch::Model::new(&source.meta);
  model.advance(&source.events, u64::MAX);
  assert_eq!(model.hunters[&1].reads, 1);
  assert!(model.paths["src/words.c"].file);
  let finding = &model.findings[&1];
  assert_eq!(finding.path, "src/words.c");
  assert_eq!(
    finding.title,
    "reverse_words leaves the last word backwards"
  );
  assert_eq!(finding.reviews, vec![(Some(1), "confirm".to_owned())]);
  assert!(model.hunters.values().all(|hunter| hunter.ended.is_some()));

  let findings =
    std::fs::read_to_string(scratch.path().join("run/findings.md")).expect("findings");
  assert!(
    findings.contains("## #1 by hunter-0 (high): 1 confirm, 0 refute, 0 unsure"),
    "{findings}"
  );
  assert!(
    findings
      .contains("- hunter-1: REVIEW of #1 (confirm): the loop only reverses at spaces"),
    "{findings}"
  );
}

#[test]
fn a_looping_reply_is_collapsed_and_the_model_told_to_stop() {
  let scratch = tempfile::tempdir().expect("tempdir");
  let repo = scratch.path().join("textkit");
  sample_repo(&repo);

  let read = ("read_file", json!({ "path": "README.md" }));
  let network = Scripted::new(vec![
    json!({ "role": "assistant", "content": "Let me look at the source code. ".repeat(50) }),
    calls(&[read.clone(), read.clone(), read]),
  ]);
  let hunt = Hunt {
    mode: Mode::Audit,
    focus: Vec::new(),
    repo,
    reference: "HEAD".to_owned(),
    prompt: "Find a lockup.".to_owned(),
    agents: 1,
    live: false,
    max_turns: 10,
    run_dir: scratch.path().join("run"),
    run_id: "loop".to_owned(),
  };
  let hunters = run(&hunt, |_| network.clone()).expect("hunt");
  assert_eq!(hunters[0].result["loops"], 1);

  let requests = network.requests.lock().expect("lock");
  let messages = requests[1]["messages"].as_array().expect("messages");
  // The model sees its loop collapsed, then a nudge, not 50 copies.
  let looped = &messages[messages.len() - 2];
  assert_eq!(
    looped["content"],
    "Let me look at the source code. [repeated 50 times] "
  );
  assert!(
    messages[messages.len() - 1]["content"]
      .as_str()
      .expect("nudge")
      .contains("stuck repeating")
  );
  // The third identical call is flagged; the first two aren't.
  let tools: Vec<&str> = requests[2]["messages"]
    .as_array()
    .expect("messages")
    .iter()
    .filter(|m| m["role"] == "tool")
    .map(|m| m["content"].as_str().unwrap_or(""))
    .collect();
  assert!(!tools[1].starts_with("(note"), "{}", tools[1]);
  assert!(
    tools[2].starts_with("(note: you've made this exact call 3 times, first at turn 2."),
    "{}",
    tools[2]
  );
  let stream =
    std::fs::read_to_string(scratch.path().join("run/stream.log")).expect("stream");
  assert!(stream.contains("says: t1 (stuck repeating itself) Let me look at the source code. [repeated 50 times]"), "{stream}");
}
