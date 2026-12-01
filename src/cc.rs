//! A C compiler for the hunters' sandboxes.
//!
//! The guest side is xcc's `wcc` (<https://github.com/tyfkda/xcc>), built by
//! `cc/build.sh` with wasi-sdk and pocket's libpocket, and installed with its
//! libc at [`WCC_PATH`], `/usr/include` and `/usr/lib`. [`CC_PATH`] is a `#!`
//! script (`cc/cc.ts`, compiled to `cc/bin/cc`) that runs wcc and then hands
//! the module it linked to the host's [`FINALIZE`] tool.
//!
//! wcc's output links xcc's libc, not libpocket, and isn't asyncified, so
//! pocket-wasi would refuse it. [`finalize`] closes the gap on the host: it
//! exports the shadow stack pointer as `__stack_pointer`, adds the
//! `__pocket_v1` marker, and runs Binaryen's Asyncify (the `wasm-opt` on
//! `PATH`, or `WASM_OPT`). [`Compiler`] serves it as a tool and caches results
//! by hash, so a fleet rebuilding the same program pays once.
//!
//! The marker is a promise this module doesn't fully keep: xcc's libc resolves
//! relative paths against its own working directory, which starts at `/`, not
//! against the process's. Compiled programs should use absolute paths.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use pocket_abi::{Effect, Errno, SysError, SysResult, ToolDescriptor};
use pocket_sandbox::Sandbox;
use pocket_sandbox::{Caller, Host};
use pocket_vfs::Op;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::machine::write;

/// The compiler, asyncified and linked with libpocket.
pub const WCC: &[u8] = include_bytes!("../cc/wcc.wasm");

/// Where [`WCC`] goes in the guest; `cc` runs it from there.
pub const WCC_PATH: &str = "/usr/lib/cc/wcc.wasm";

/// The `cc` script, installed as an executable at [`CC_PATH`].
pub const CC: &str = include_str!("../cc/bin/cc");

/// Where [`CC`] goes in the guest.
pub const CC_PATH: &str = "/usr/bin/cc";

/// xcc's headers and libc as `(guest path, bytes)`, under `/usr`.
pub const SYSROOT: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/sysroot.rs"));

/// The name [`Compiler`] serves [`finalize`] under.
pub const FINALIZE: &str = "wasm.finalize";

/// Binaryen features the engine's Wasmtime configuration accepts.
const WASM_OPT_FEATURES: &[&str] = &[
  "--enable-bulk-memory",
  "--enable-bulk-memory-opt",
  "--enable-sign-ext",
  "--enable-nontrapping-float-to-int",
  "--enable-mutable-globals",
  "--enable-multivalue",
  "--enable-reference-types",
];

/// Installs the compiler in `sandbox`: wcc, the `cc` script and the sysroot.
pub fn install(sandbox: &Sandbox) -> SysResult<()> {
  for (path, bytes) in SYSROOT {
    write(sandbox, path, bytes, 0o644)?;
  }
  write(sandbox, WCC_PATH, WCC, 0o755)?;
  write(sandbox, CC_PATH, CC.as_bytes(), 0o755)
}

/// Makes a module wcc linked loadable by pocket-wasi. Returns a message the
/// guest can show when the module can't be.
pub fn finalize(wasm: &[u8]) -> Result<Vec<u8>, String> {
  let mut module = walrus::Module::from_buffer(wasm)
    .map_err(|error| format!("not a wasm module: {error:#}"))?;

  if let Some(import) = module
    .imports
    .iter()
    .find(|import| import.module != "wasi_snapshot_preview1" && import.module != "pocket")
  {
    return Err(format!(
      "imports {}.{}; only wasi_snapshot_preview1 and pocket are served",
      import.module, import.name
    ));
  }

  let has_export = |module: &walrus::Module, name: &str| {
    module.exports.iter().any(|export| export.name == name)
  };
  if !has_export(&module, "__stack_pointer") {
    let mutable_i32 =
      |global: &&walrus::Global| global.mutable && global.ty == walrus::ValType::I32;
    let stack_pointer = module
      .globals
      .iter()
      .filter(mutable_i32)
      .find(|global| global.name.as_deref() == Some("__stack_pointer"))
      .or_else(|| module.globals.iter().find(mutable_i32))
      .map(walrus::Global::id)
      .ok_or("found no stack pointer: no mutable i32 global")?;
    module.exports.add("__stack_pointer", stack_pointer);
  }
  if !has_export(&module, "__pocket_v1") {
    let marker = walrus::FunctionBuilder::new(&mut module.types, &[], &[])
      .finish(Vec::new(), &mut module.funcs);
    module.exports.add("__pocket_v1", marker);
  }

  let dir = tempfile::tempdir().map_err(|error| format!("temp dir: {error}"))?;
  let input = dir.path().join("in.wasm");
  let output = dir.path().join("out.wasm");
  module
    .emit_wasm_file(&input)
    .map_err(|error| format!("writing the module: {error:#}"))?;
  let wasm_opt = std::env::var_os("WASM_OPT").unwrap_or_else(|| "wasm-opt".into());
  let result = Command::new(&wasm_opt)
    .arg(&input)
    .args(WASM_OPT_FEATURES)
    .args(["--asyncify", "-O2", "-o"])
    .arg(&output)
    .output()
    .map_err(|error| format!("running {}: {error}", wasm_opt.to_string_lossy()))?;
  if !result.status.success() {
    return Err(format!(
      "asyncify failed: {}",
      String::from_utf8_lossy(&result.stderr).trim()
    ));
  }
  std::fs::read(&output).map_err(|error| format!("reading asyncified module: {error}"))
}

/// Finalized modules by the SHA-256 of what went in.
type Finished = HashMap<[u8; 32], Arc<Vec<u8>>>;

/// Serves [`FINALIZE`]: `{ "wasm": base64 }` in, `{ "wasm": base64 }` out.
/// Results are cached by the input's SHA-256 and shared by every clone.
#[derive(Debug, Clone, Default)]
pub struct Compiler {
  finished: Arc<Mutex<Finished>>,
}

impl Compiler {
  pub fn new() -> Self {
    Self::default()
  }

  /// The tool this serves.
  pub fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
      name: FINALIZE.to_owned(),
      description: "Make a wasm module wcc linked loadable: export its stack pointer, \
                    mark it as pocket-compatible, and asyncify it"
        .to_owned(),
      input_schema: json!({
        "type": "object",
        "properties": { "wasm": { "type": "string", "contentEncoding": "base64" } },
        "required": ["wasm"],
      }),
      output_schema: json!({
        "type": "object",
        "properties": { "wasm": { "type": "string", "contentEncoding": "base64" } },
      }),
      effects: vec![Effect::Pure],
      default_effect: Effect::Pure,
    }
  }

  /// Handles a [`FINALIZE`] call. Asyncify takes a while on a big module, so
  /// it runs on a thread of its own.
  pub fn call(&self, arguments: &Value) -> Op<Value> {
    let Some(encoded) = arguments["wasm"].as_str() else {
      return Op::err(SysError::invalid("wasm.finalize needs { wasm: <base64> }"));
    };
    let wasm = match BASE64.decode(encoded) {
      Ok(wasm) => wasm,
      Err(error) => {
        return Op::err(SysError::invalid(format!("wasm is not base64: {error}")));
      }
    };
    let key: [u8; 32] = Sha256::digest(&wasm).into();
    if let Some(done) = self.lock().get(&key) {
      return Op::ok(json!({ "wasm": BASE64.encode(done.as_slice()), "cached": true }));
    }
    let finished = Arc::clone(&self.finished);
    let (sender, receiver) = futures_channel::oneshot::channel();
    std::thread::spawn(move || {
      let _ = sender.send(finalize(&wasm));
    });
    Op::later(async move {
      let module = receiver
        .await
        .map_err(|_| SysError::new(Errno::Ecanceled, "wasm.finalize was dropped"))?
        .map_err(SysError::invalid)?;
      let encoded = BASE64.encode(&module);
      finished
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, Arc::new(module));
      Ok(json!({ "wasm": encoded, "cached": false }))
    })
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, Finished> {
    self.finished.lock().unwrap_or_else(PoisonError::into_inner)
  }
}

impl Host for Compiler {
  fn tools(&self) -> Vec<ToolDescriptor> {
    vec![Self::descriptor()]
  }

  fn call(
    &self,
    _caller: &Caller,
    name: &str,
    arguments: Value,
    _effect: Effect,
  ) -> Op<Value> {
    if name == FINALIZE {
      self.call(&arguments)
    } else {
      Op::err(SysError::not_found(format!("tool {name}")))
    }
  }
}
