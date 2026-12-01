//! A hunter's machine: a pocket [`Sandbox`] with a [`Launcher`] for the
//! programs its agent starts, and the loop that runs the agent.
//!
//! The agent is JavaScript, run by pocket's `QuickJS` engine as the sandbox's
//! root process on a thread of its own. What it spawns is one of two things:
//!
//! - a `#!` script whose interpreter is `node` (the compiler's `cc` is one),
//!   run by the same engine as a child process;
//! - a WASI module, such as wcc or a program wcc built, run by pocket-wasi.
//!
//! Each child runs on its own thread until it exits. Modules are compiled once
//! per hunt and shared by every machine, so ten hunters running wcc compile it
//! once. A module the host didn't install (one a hunter built) runs with a
//! fuel limit, so a test that loops forever fails instead of hanging the hunt.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use pocket_abi::{Exit, Runner, SysError, SysResult};
use pocket_sandbox::{Builder, Executable, Image, Launched, Launcher, Run, Sandbox};
use pocket_wasi::Program;
use pocket_wasmtime::WasmRunner;
use sha2::{Digest, Sha256};

/// The most fuel a program a hunter built may use by default: about half a
/// minute of work on a laptop, far more than a test needs and short enough
/// that an endless loop ends.
pub const GUEST_FUEL: u64 = 1_000_000_000_000;

/// The interpreter a `#!` script names for the `QuickJS` engine.
const NODE: &str = "node";

/// The status a child gets when it couldn't be run at all, as a shell's 127.
const NOT_RUN: i32 = 127;

/// Compiled modules by the SHA-256 of their bytes, shared by every machine in
/// a hunt. A clone shares the cache.
#[derive(Clone)]
pub struct Programs {
  compiled: Arc<Mutex<HashMap<[u8; 32], Arc<Program>>>>,
  /// The fuel limit for modules the host didn't install.
  fuel: u64,
  /// Digests of the modules the host installed, which run without a fuel
  /// limit.
  trusted: Arc<Mutex<Vec<[u8; 32]>>>,
}

impl fmt::Debug for Programs {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter
      .debug_struct("Programs")
      .field("compiled", &self.lock().len())
      .field("fuel", &self.fuel)
      .finish()
  }
}

impl Default for Programs {
  fn default() -> Self {
    Self::with_fuel(GUEST_FUEL)
  }
}

impl Programs {
  pub fn new() -> Self {
    Self::default()
  }

  /// A cache whose modules built in the guest may use at most `fuel` each.
  pub fn with_fuel(fuel: u64) -> Self {
    Self {
      compiled: Arc::default(),
      fuel,
      trusted: Arc::default(),
    }
  }

  /// Marks `wasm` as the host's own: it runs without a fuel limit.
  pub fn trust(&self, wasm: &[u8]) {
    let digest: [u8; 32] = Sha256::digest(wasm).into();
    let mut trusted = self.trusted.lock().unwrap_or_else(PoisonError::into_inner);
    if !trusted.contains(&digest) {
      trusted.push(digest);
    }
  }

  /// `wasm`, compiled, from the cache or now.
  fn program(&self, wasm: &[u8]) -> SysResult<Arc<Program>> {
    let digest: [u8; 32] = Sha256::digest(wasm).into();
    if let Some(program) = self.lock().get(&digest) {
      return Ok(Arc::clone(program));
    }
    let trusted = self
      .trusted
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .contains(&digest);
    let fuel = (!trusted).then_some(self.fuel);
    let program = Program::with_fuel(wasm, fuel)
      .map_err(|error| SysError::invalid(format!("can't run this module: {error}")))?;
    let program = Arc::new(program);
    self.lock().insert(digest, Arc::clone(&program));
    Ok(program)
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 32], Arc<Program>>> {
    self.compiled.lock().unwrap_or_else(PoisonError::into_inner)
  }
}

impl Launcher for Programs {
  fn launch(&self, executable: Executable, launched: Launched) -> SysResult<()> {
    match executable.image {
      Image::Wasm(wasm) => {
        let program = self.program(&wasm)?;
        spawn(&executable.path, move || {
          let process = launched.process().clone();
          let code = program
            .run(Box::new(process.clone()))
            .unwrap_or_else(|error| {
              let _ = process.report(&error.to_string());
              NOT_RUN
            });
          launched.exit(code);
        })
      }
      Image::Script {
        interpreter,
        source,
      } if interpreter == NODE => spawn(&executable.path, move || {
        let process = launched.process().clone();
        let code = match javascript(&process, &source) {
          Ok(Exit::Done(_)) => 0,
          Ok(Exit::Failed(message)) => {
            let _ = process.report(&message);
            1
          }
          Err(message) => {
            let _ = process.report(&message);
            NOT_RUN
          }
        };
        launched.exit(code);
      }),
      Image::Script { interpreter, .. } => Err(SysError::not_found(format!(
        "{}: no interpreter {interpreter}",
        executable.path
      ))),
    }
  }
}

fn spawn(path: &str, run: impl FnOnce() + Send + 'static) -> SysResult<()> {
  std::thread::Builder::new()
    .name(path.chars().take(32).collect())
    .spawn(run)
    .map(drop)
    .map_err(|error| SysError::invalid(format!("starting {path}: {error}")))
}

/// Runs `source` as a JavaScript program in `process`, on this thread, until
/// it exits. A `#!` line is dropped: the engine would read it as code.
pub fn javascript(
  process: &pocket_sandbox::Process,
  source: &str,
) -> Result<Exit, String> {
  let source = if source.starts_with("#!") {
    // Keep the line count, so errors name the script's own lines.
    source.split_once('\n').map_or("", |(_, rest)| rest)
  } else {
    source
  };
  let mut runner = WasmRunner::new(Box::new(process.clone()))
    .map_err(|error| format!("starting the engine: {error}"))?;
  runner
    .start(source)
    .map_err(|error| format!("starting the script: {error}"))?;
  match process.run(&mut runner) {
    Ok(Run::Exited(exit)) => Ok(exit),
    Ok(Run::Held(held)) => Err(format!("{} calls held for approval", held.len())),
    Err(error) => Err(format!("the engine failed: {error}")),
  }
}

/// Builds a sandbox from `builder` that can spawn programs through
/// `programs`, with the C compiler installed.
pub fn boot(builder: Builder, programs: &Programs) -> SysResult<Sandbox> {
  programs.trust(crate::cc::WCC);
  let sandbox = builder
    .launcher(programs.clone())
    .allow_guest_wasm()
    .env("PATH", "/usr/bin:/bin")
    .build()?;
  crate::cc::install(&sandbox)?;
  Ok(sandbox)
}

/// Writes `bytes` to `path` in `sandbox` with permission bits `mode`, making
/// its directory first.
pub fn write(sandbox: &Sandbox, path: &str, bytes: &[u8], mode: u32) -> SysResult<()> {
  if let Some((dir, _)) = path.rsplit_once('/').filter(|(dir, _)| !dir.is_empty()) {
    sandbox.mkdir_all(dir)?;
  }
  sandbox.write_file(path, bytes, mode)
}
