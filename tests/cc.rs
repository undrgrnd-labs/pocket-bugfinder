//! Compiles and runs C inside a machine: `cc` runs wcc as a guest, and the
//! host's wasm.finalize makes its output runnable.

use pocket_abi::Exit;
use pocket_bugfinder::cc::Compiler;
use pocket_bugfinder::machine::{self, Programs};
use pocket_sandbox::Sandbox;
use serde_json::Value;

const HELLO: &str = r#"
#include <stdio.h>
#include <stdlib.h>

static int square(int x) { return x * x; }

int main(int argc, char **argv) {
  int *values = malloc(4 * sizeof(int));
  for (int i = 0; i < 4; i++) values[i] = square(i);
  printf("hello from wcc: %d argc=%d %s\n", values[3], argc, argc > 1 ? argv[1] : "-");
  int first = values[0];
  free(values);
  return first == 0 ? 7 : 1;
}
"#;

/// A machine with the compiler, whose programs get a small fuel allowance so
/// the endless loop below ends quickly.
fn sandbox() -> Sandbox {
  let programs = Programs::with_fuel(20_000_000_000);
  machine::boot(Sandbox::builder().host(Compiler::new()), &programs).expect("boot")
}

/// Runs `script` as the root program and returns what it printed as JSON.
fn run(sandbox: &Sandbox, script: &str) -> Value {
  match machine::javascript(&sandbox.root(), script).expect("run") {
    Exit::Done(output) => serde_json::from_str(&output).expect("json"),
    Exit::Failed(message) => panic!("script failed: {message}"),
  }
}

#[test]
fn compiles_and_runs_c() {
  let sandbox = sandbox();
  machine::write(&sandbox, "/work/hello.c", HELLO.as_bytes(), 0o644).expect("write");
  let result = run(
    &sandbox,
    r#"
    const { spawnSync } = await import("node:child_process");
    const built = spawnSync("cc", ["-g", "-O2", "-o", "/work/hello", "/work/hello.c"], { encoding: "utf8" });
    const ran = spawnSync("/work/hello", ["there"], { encoding: "utf8" });
    ({ built: [built.status, built.stdout, built.stderr, String(built.error ?? "")], ran: [ran.status, ran.stdout, ran.stderr] });
    "#,
  );
  assert_eq!(result["built"][0], 0, "cc: {result}");
  assert_eq!(
    result["ran"][1], "hello from wcc: 9 argc=2 there\n",
    "{result}"
  );
  assert_eq!(result["ran"][0], 7, "{result}");
}

#[test]
fn reports_compile_errors() {
  let sandbox = sandbox();
  machine::write(
    &sandbox,
    "/work/bad.c",
    b"int main(void) { return nope; }\n",
    0o644,
  )
  .expect("write");
  let result = run(
    &sandbox,
    r#"
    const { spawnSync } = await import("node:child_process");
    const built = spawnSync("cc", ["-o", "/work/bad", "/work/bad.c"], { encoding: "utf8" });
    ([built.status, built.stderr]);
    "#,
  );
  assert_ne!(result[0], 0, "{result}");
  assert!(
    result[1].as_str().unwrap_or("").contains("nope"),
    "{result}"
  );
}

/// Loops forever, over an array on the stack: a program with no stack at all
/// has no stack pointer for finalize to export.
const SPIN: &str = "#include <stdio.h>\nint main(void) {\n  int counts[16];\n  for (unsigned i = 0;; i++) counts[i & 15] += i;\n}\n";

#[test]
fn a_program_that_never_ends_runs_out_of_fuel() {
  let sandbox = sandbox();
  machine::write(&sandbox, "/work/spin.c", SPIN.as_bytes(), 0o644).expect("write");
  let result = run(
    &sandbox,
    r#"
    const { spawnSync } = await import("node:child_process");
    const built = spawnSync("cc", ["-o", "/work/spin", "/work/spin.c"], { encoding: "utf8" });
    const ran = spawnSync("/work/spin", [], { encoding: "utf8" });
    ([built.status, ran.status, ran.stderr, built.stderr]);
    "#,
  );
  assert_eq!(result[0], 0, "{result}");
  assert_ne!(result[1], 0, "{result}");
  assert!(
    result[2].as_str().unwrap_or("").contains("fuel"),
    "{result}"
  );
}
