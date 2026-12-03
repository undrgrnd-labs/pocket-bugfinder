//! `pocket-bugfinder --repo <repo> --task "<what to do>" [flags]` sends a
//! fleet of hunters after a bug; `pocket-bugfinder watch <run-dir>` watches
//! one.
//!
//! `--repo` is a local repository's path, or `git:<url>` for one to fetch:
//! `git:https://github.com/owner/name`, say. A fetched repository is kept in
//! a cache (`$XDG_CACHE_HOME/pocket-bugfinder`, or `~/.cache`), so the next
//! hunt on it fetches only what changed, and the hunters' commits land there.
//! `--task` is the bug report or the job; `--task-file f` reads it from a
//! file instead. `--folder dir` (as many as you like) deals the source files
//! under those directories out to the hunters as starting points, so they
//! spread out instead of all starting at the top.
//!
//! The other hunt flags: `--agents N` (default 3), `--model` (default
//! `deepseek/deepseek-v4-flash`), `--turns` (default 30), `--ref` (the
//! branch, tag or commit to start from; default `HEAD`), `--audit` (file and
//! review findings instead of proving a fix: for code that can't be built
//! here, like a kernel), `--quiet` (don't print the hunters' talk and the
//! board as it happens; `stream.log` in the run directory still has it),
//! `--providers a,b` (OpenRouter endpoints to try first, in order; default
//! DeepInfra's fp8 flex tier, then its standard fp8 tier; `any` lets OpenRouter
//! choose), `--quant q` (only endpoints serving this quantization, as a
//! fallback too; default `fp8`; `any` for no limit), `--endpoint url` (send
//! the model calls to another OpenAI-compatible chat completions URL instead
//! of OpenRouter's; `--providers` and `--quant` don't apply there), `--tui`
//! (watch the hunt in a full-screen terminal view as it runs, instead of its
//! talk scrolling past; the summary prints when you quit it).
//!
//! `watch <run-dir> [--speed N] [--from-start]` opens the same view on a run
//! directory: live, if that hunt is still running (in another terminal, say),
//! or as a replay at N times real speed (default 30) if it's over. See
//! `src/watch/ui.rs` for the keys. On the Linux console (`TERM=linux`) it
//! draws with ASCII marks and 16 colours, since the console font has little
//! beyond box drawing; `--console` or `--rich` overrides that.
//!
//! A hunt needs OPENROUTER_API_KEY (or BUGFINDER_API_KEY with `--endpoint`),
//! in the environment or a `.env` in this directory or above, and `git` and
//! Binaryen's `wasm-opt` on `PATH`. See `src/lib.rs` for what a hunt does, and
//! `scripts/make-sample.sh` and `scripts/fetch-linux.sh` for repositories to
//! try it on.

use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pocket_abi::SysError;
use pocket_bugfinder::repo::Repo;
use pocket_bugfinder::watch::{Meta, ui};
use pocket_bugfinder::{Hunt, Hunter, Mode, run, spread};
use pocket_sandbox::FetchRequest;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const OPENROUTER: &str = "https://openrouter.ai/api/v1/chat/completions";
const USAGE: &str = "usage: pocket-bugfinder --repo <path|git:url> --task \"<what to do>\" \
                     [--folder dir]... [--task-file f] [--agents N] [--model M] [--turns N] [--ref R] [--audit] [--quiet] [--providers a,b|any] [--quant q|any] [--endpoint url] [--tui] [--console|--rich]\n       \
                     pocket-bugfinder watch <run-dir> [--speed N] [--from-start] [--console|--rich]";

fn usage(problem: impl std::fmt::Display) -> ! {
  eprintln!("{problem}\n{USAGE}");
  exit(2)
}

/// What the command line asks for, for a hunt.
struct Args {
  /// A path, or `git:<url>`.
  repo: String,
  task: String,
  agents: usize,
  model: String,
  turns: usize,
  reference: String,
  mode: Mode,
  folders: Vec<String>,
  live: bool,
  /// OpenRouter endpoints to try first, or `any`.
  providers: String,
  /// The only quantization to accept, or `any`.
  quant: String,
  /// The chat completions URL the hunters' model calls go to.
  endpoint: String,
  tui: bool,
  view: ui::Options,
}

impl Args {
  fn parse(args: impl Iterator<Item = String>) -> Self {
    let mut parsed = Self {
      repo: String::new(),
      task: String::new(),
      agents: 3,
      model: "deepseek/deepseek-v4-flash".to_owned(),
      turns: 30,
      reference: "HEAD".to_owned(),
      mode: Mode::Fix,
      folders: Vec::new(),
      live: true,
      // The cheapest fp8 endpoint (best-effort tier: about twice the latency
      // of the standard one), then the standard one, then any other fp8.
      providers: "deepinfra/fp8/flex,deepinfra/fp8".to_owned(),
      quant: "fp8".to_owned(),
      endpoint: OPENROUTER.to_owned(),
      tui: false,
      view: ui::Options::default(),
    };
    let mut args = args;
    while let Some(arg) = args.next() {
      let mut value = || {
        args
          .next()
          .unwrap_or_else(|| usage(format!("{arg} needs a value")))
      };
      match arg.as_str() {
        "--agents" => parsed.agents = number(&arg, &value()),
        "--model" => parsed.model = value(),
        "--turns" => parsed.turns = number(&arg, &value()),
        "--ref" => parsed.reference = value(),
        "--audit" => parsed.mode = Mode::Audit,
        "--quiet" => parsed.live = false,
        "--tui" => parsed.tui = true,
        "--console" => parsed.view.console = true,
        "--rich" => parsed.view.console = false,
        "--providers" => parsed.providers = value(),
        "--quant" => parsed.quant = value(),
        "--endpoint" => parsed.endpoint = value(),
        "--repo" => parsed.repo = value(),
        "--task" => parsed.task = value(),
        "--task-file" => {
          let path = value();
          parsed.task = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| usage(format!("--task-file {path}: {error}")));
        }
        "--folder" => {
          let folder = value();
          let folder = folder.trim_start_matches("./").trim_end_matches('/');
          parsed.folders.push(folder.to_owned());
        }
        flag if flag.starts_with("--") => usage(format!("unknown flag {flag}")),
        _ => usage(format!(
          "unexpected {arg}: the repository is --repo, the task --task"
        )),
      }
    }
    if parsed.repo.is_empty() {
      usage("need --repo");
    }
    if parsed.task.trim().is_empty() {
      usage("need --task (or --task-file)");
    }
    parsed
  }

  /// OpenRouter's `provider` object for these flags: which endpoints, and
  /// which quantization. Empty when both are `any`.
  fn routing(&self) -> Map<String, Value> {
    let mut routing = Map::new();
    if self.providers != "any" {
      routing.insert(
        "order".to_owned(),
        json!(self.providers.split(',').collect::<Vec<_>>()),
      );
      routing.insert("allow_fallbacks".to_owned(), json!(true));
    }
    if self.quant != "any" {
      routing.insert("quantizations".to_owned(), json!([self.quant]));
    }
    routing
  }
}

fn number(flag: &str, value: &str) -> usize {
  value
    .parse()
    .unwrap_or_else(|_| usage(format!("{flag} needs a number, not {value}")))
}

impl Args {
  fn openrouter(&self) -> bool {
    self.endpoint == OPENROUTER
  }

  /// The variable the endpoint's key is in.
  fn key_name(&self) -> &'static str {
    if self.openrouter() {
      "OPENROUTER_API_KEY"
    } else {
      "BUGFINDER_API_KEY"
    }
  }

  /// The endpoint's origin, with a trailing `/`: where the key may go.
  fn origin(&self) -> String {
    let (scheme, rest) = self
      .endpoint
      .split_once("://")
      .unwrap_or_else(|| usage(format!("--endpoint {}: not a URL", self.endpoint)));
    let host = rest.split('/').next().unwrap_or(rest);
    format!("{scheme}://{host}/")
  }
}

/// `name` from the environment, or from a `.env` here or above.
fn key(name: &str) -> Option<String> {
  if let Ok(key) = std::env::var(name) {
    return Some(key);
  }
  let mut dir = std::env::current_dir().ok()?;
  loop {
    if let Ok(text) = std::fs::read_to_string(dir.join(".env")) {
      for line in text.lines() {
        let value = line
          .trim()
          .strip_prefix(name)
          .and_then(|line| line.strip_prefix('='));
        if let Some(value) = value {
          return Some(value.trim().trim_matches('"').to_owned());
        }
      }
    }
    if !dir.pop() {
      return None;
    }
  }
}

/// `watch <run-dir> [--speed N] [--from-start]`.
fn watch(args: impl Iterator<Item = String>) {
  let mut options = ui::Options::default();
  let mut dir = None;
  let mut args = args;
  while let Some(arg) = args.next() {
    match arg.as_str() {
      "--speed" => {
        options.speed = args
          .next()
          .and_then(|speed| speed.parse().ok())
          .unwrap_or_else(|| usage("--speed needs a number"));
      }
      "--from-start" => options.from_start = true,
      "--console" => options.console = true,
      "--rich" => options.console = false,
      flag if flag.starts_with("--") => usage(format!("unknown flag {flag}")),
      _ => dir = Some(PathBuf::from(arg)),
    }
  }
  let dir = dir.unwrap_or_else(|| usage("need a run directory"));
  if !dir.is_dir() {
    eprintln!("{}: no such run directory", dir.display());
    exit(2);
  }
  if let Err(error) = ui::run(&dir, options) {
    eprintln!("watch: {error}");
    exit(1);
  }
}

/// The network hunter `id` gets: the model endpoint only, with the key added
/// on the host, and the model and routing pinned whatever the guest asks for.
/// The agent always asks OpenRouter; with `--endpoint` the call goes there
/// instead, without OpenRouter's own fields.
fn model_network(http: &pocket_http::Http, args: &Args, id: usize) -> pocket_http::Http {
  let model = args.model.clone();
  let routing = args.routing();
  let endpoint = (!args.openrouter()).then(|| args.endpoint.clone());
  http
    .caller(format!("hunter-{id}"))
    .rewrite(move |request: &mut FetchRequest| {
      let mut body: Value = serde_json::from_slice(&request.body)
        .map_err(|error| SysError::invalid(format!("request body: {error}")))?;
      // Pin the model: the guest can't pick a pricier one.
      body["model"] = json!(model);
      // And where it runs: the guest can't route around the pin either.
      if let Some(object) = body.as_object_mut() {
        object.remove("provider");
        if let Some(endpoint) = &endpoint {
          object.remove("usage");
          request.url.clone_from(endpoint);
        } else if !routing.is_empty() {
          object.insert("provider".to_owned(), Value::Object(routing.clone()));
        }
      }
      request.body = serde_json::to_vec(&body).expect("json");
      Ok(())
    })
    .build()
}

fn main() {
  let mut args = std::env::args().skip(1).peekable();
  if args.peek().is_some_and(|arg| arg == "watch") {
    args.next();
    return watch(args);
  }
  let args = Args::parse(args);
  let key = key(args.key_name()).unwrap_or_else(|| {
    eprintln!("set {} (or put it in .env)", args.key_name());
    exit(2)
  });

  let run_id = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|elapsed| elapsed.as_secs())
    .unwrap_or_default()
    .to_string();
  let (repo, base) = checkout(&args.repo, &args.reference);
  let focus = if args.folders.is_empty() {
    Vec::new()
  } else {
    let focus = spread(&repo, &base, &args.folders, args.agents)
      .unwrap_or_else(|error| usage(format!("--folder: {error}")));
    if focus.is_empty() {
      usage(format!(
        "--folder: no source files under {} at {}",
        args.folders.join(", "),
        args.reference
      ));
    }
    focus
  };
  let hunt = Hunt {
    mode: args.mode,
    focus,
    repo,
    reference: base,
    prompt: args.task.clone(),
    agents: args.agents,
    max_turns: args.turns,
    // The view has the talk; printing it too would scribble over the view.
    live: args.live && !args.tui,
    run_dir: PathBuf::from(format!("runs/bugfinder-{run_id}")),
    run_id,
  };

  // For the watch view: what this hunt is.
  std::fs::create_dir_all(&hunt.run_dir)
    .unwrap_or_else(|error| panic!("{}: {error}", hunt.run_dir.display()));
  let meta = Meta {
    prompt: hunt.prompt.clone(),
    model: args.model.clone(),
    mode: hunt.mode.name().to_owned(),
    agents: hunt.agents,
    repo: hunt.repo.display().to_string(),
    focus: hunt.focus.clone(),
  };
  std::fs::write(
    hunt.run_dir.join("hunt.json"),
    serde_json::to_string_pretty(&meta).expect("json"),
  )
  .unwrap_or_else(|error| panic!("hunt.json: {error}"));

  let http = pocket_http::Http::builder()
    .allow(&args.endpoint)
    .header(&args.origin(), "authorization", format!("Bearer {key}"))
    .concurrency(32)
    .timeout(Duration::from_secs(180))
    .build();
  let view = args.tui.then(|| {
    let dir = hunt.run_dir.clone();
    let options = args.view.clone();
    std::thread::spawn(move || {
      let result = ui::run(&dir, options);
      if !dir.join("results.json").exists() {
        println!(
          "The hunt goes on; the summary prints when it's done. To watch again: \
           pocket-bugfinder watch {}",
          dir.display()
        );
      }
      result
    })
  });
  if !args.tui {
    if args.openrouter() {
      println!(
        "Model {}, providers {}, quantization {}",
        args.model, args.providers, args.quant
      );
    } else {
      println!("Model {} at {}", args.model, args.endpoint);
    }
    println!(
      "Logs in {0}; follow every tool call with: tail -f {0}/stream.log",
      hunt.run_dir.display()
    );
  }
  let began = Instant::now();
  let hunters =
    run(&hunt, |id| model_network(&http, &args, id)).unwrap_or_else(|error| {
      if args.tui {
        ratatui::restore();
      }
      eprintln!("hunt failed: {error}");
      exit(1)
    });
  // The summary waits for the view to close.
  if let Some(view) = view {
    match view.join() {
      Ok(Ok(())) => {}
      Ok(Err(error)) => eprintln!("the watch view failed: {error}"),
      Err(_) => eprintln!("the watch view crashed"),
    }
  }

  for hunter in &hunters {
    summarize(&hunt, hunter);
  }
  let cost: f64 = hunters.iter().map(Hunter::cost).sum();
  println!(
    "Done in {:.1}s, cost ${cost:.4}; logs and patches in {}",
    began.elapsed().as_secs_f64(),
    hunt.run_dir.display()
  );
}

/// The repository `spec` names (a path, or `git:<url>` to fetch into the
/// cache) and the commit `reference` is in it.
fn checkout(spec: &str, reference: &str) -> (PathBuf, String) {
  if let Some(url) = spec.strip_prefix("git:") {
    let dir = cache().join(cache_name(url));
    eprintln!("Fetching {reference} from {url} into {}", dir.display());
    let (repo, commit) = Repo::fetch(&dir, url, reference)
      .unwrap_or_else(|error| usage(format!("--repo {spec}: {error}")));
    return (repo.dir().to_owned(), commit);
  }
  let dir = Path::new(spec)
    .canonicalize()
    .unwrap_or_else(|error| usage(format!("--repo {spec}: {error}")));
  let commit = Repo::open(&dir)
    .and_then(|repo| repo.resolve(reference))
    .unwrap_or_else(|error| usage(format!("--repo {spec}: {error}")))
    .unwrap_or_else(|| usage(format!("--repo {spec}: no commit {reference}")));
  (dir, commit)
}

/// Where fetched repositories are kept.
fn cache() -> PathBuf {
  let base = std::env::var_os("XDG_CACHE_HOME")
    .filter(|dir| !dir.is_empty())
    .map(PathBuf::from)
    .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache")))
    .unwrap_or_else(std::env::temp_dir);
  base.join("pocket-bugfinder")
}

/// A directory name for `url`'s cache: its last part, readable, and a hash,
/// so two repositories with the same name don't share one.
fn cache_name(url: &str) -> String {
  let last = url
    .trim_end_matches('/')
    .rsplit(['/', ':'])
    .next()
    .unwrap_or_default()
    .trim_end_matches(".git");
  let readable: String = last
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || "-_.".contains(c) {
        c
      } else {
        '_'
      }
    })
    .take(40)
    .collect();
  let digest = Sha256::digest(url.as_bytes());
  let hash: String = digest[..6]
    .iter()
    .map(|byte| format!("{byte:02x}"))
    .collect();
  format!("{readable}-{hash}.git")
}

/// Prints what `hunter` came back with.
fn summarize(hunt: &Hunt, hunter: &Hunter) {
  let result = &hunter.result;
  if hunt.mode == Mode::Audit {
    let found = result["findings"].as_array().map_or(0, Vec::len);
    let finished = if result["finished"].is_string() {
      ", finished"
    } else {
      ""
    };
    println!(
      "hunter-{}: {found} findings in {} turns{finished}{}",
      hunter.id,
      result["turns"],
      trouble(result)
    );
    for finding in result["findings"].as_array().into_iter().flatten() {
      println!(
        "  #{} [{}] {} ({})",
        finding["id"],
        finding["confidence"].as_str().unwrap_or("?"),
        finding["title"].as_str().unwrap_or(""),
        finding["location"].as_str().unwrap_or("")
      );
    }
  } else if hunter.verified() {
    let diff = hunter
      .reference
      .as_deref()
      .map_or(String::new(), |reference| {
        format!(
          "git -C {} diff {} {reference}",
          hunt.repo.display(),
          hunt.reference
        )
      });
    println!(
      "hunter-{}: FIXED in {} turns: {}\n  {}\n  {diff}",
      hunter.id,
      result["turns"],
      result["verified"]["summary"].as_str().unwrap_or(""),
      result["verified"]["root_cause"].as_str().unwrap_or(""),
    );
  } else {
    println!(
      "hunter-{}: not verified after {} turns{}",
      hunter.id,
      result["turns"],
      trouble(result)
    );
  }
}

/// Why a hunter stopped early, for its summary line: the model call that
/// failed, or the agent script itself dying before it could report.
fn trouble(result: &Value) -> String {
  let text = if let Some(error) = result["error"].as_str() {
    error.to_owned()
  } else if let Some(failed) = result["failed"].as_str() {
    format!("the agent script failed: {failed}")
  } else if let Some(raw) = result["raw"].as_str() {
    format!("the agent script returned no result: {raw}")
  } else {
    return String::new();
  };
  format!(" ({})", text.chars().take(300).collect::<String>())
}
