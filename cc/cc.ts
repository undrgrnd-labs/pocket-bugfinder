#!/usr/bin/env node
// cc for pocket sandboxes. It runs xcc's wcc (/usr/lib/cc/wcc.wasm), which
// preprocesses, compiles and links C to a wasm32 WASI module in one go, then
// hands a linked module to the host's wasm.finalize tool, which makes it
// something this machine can run. Built from cc.ts by build-script.sh; don't
// edit bin/cc by hand.
//
// Takes wcc's options (-o, -c, -E, -I, -D, -l, -L, -W..., -O...), plus:
//   -g / -O<n> / -std=... / -fsanitize=... are accepted and ignored, so
//   commands written for gcc or clang still work.

const fs = await import("node:fs");
const { spawnSync } = await import("node:child_process");

const WCC = "/usr/lib/cc/wcc.wasm";
const IGNORED = [/^-g\d?$/, /^-std=/, /^-f/, /^-pedantic/, /^-m/, /^-pipe$/];

function fail(message: string): never {
  process.stderr.write(`cc: ${message}\n`);
  process.exit(1);
}

const args = process.argv.slice(2);
if (args.length === 0 || args.includes("--help")) {
  process.stdout.write(
    "usage: cc [-c|-E] [-o out] [-Idir] [-Dname[=value]] [-llib] file.c...\n" +
      "Compiles C to a wasm program this machine runs (default output: a.out).\n" +
      "xcc's libc: absolute paths are safest for file I/O in compiled programs.\n",
  );
  process.exit(args.length === 0 ? 1 : 0);
}
if (args.includes("--version")) {
  process.stdout.write("cc (xcc wcc, wasm32-wasip1, pocket)\n");
  process.exit(0);
}

let output: string | undefined;
let stage: "link" | "compile" | "preprocess" = "link";
const forwarded: string[] = [];
for (let i = 0; i < args.length; i++) {
  const arg = args[i]!;
  if (arg === "-o") {
    output = args[++i] ?? fail("-o needs a file name");
  } else if (arg.startsWith("-o") && arg.length > 2) {
    output = arg.slice(2);
  } else if (arg === "-c") {
    stage = "compile";
    forwarded.push(arg);
  } else if (arg === "-E") {
    stage = "preprocess";
    forwarded.push(arg);
  } else if (IGNORED.some((pattern) => pattern.test(arg))) {
    continue;
  } else {
    forwarded.push(arg);
  }
}

if (stage !== "link") {
  const wcc = spawnSync(WCC, output ? ["-o", output, ...forwarded] : forwarded, { stdio: "inherit" });
  process.exit(wcc.error ? fail(String(wcc.error)) : (wcc.status ?? 1));
}

const target = output ?? "a.out";
fs.mkdirSync("/tmp", { recursive: true });
const linked = `/tmp/cc-${Date.now().toString(36)}-${Math.floor(Math.random() * 1e9).toString(36)}.wasm`;
const wcc = spawnSync(WCC, ["-o", linked, ...forwarded], { stdio: "inherit" });
if (wcc.error) {
  fail(String(wcc.error));
}
if (wcc.status !== 0) {
  process.exit(wcc.status ?? 1);
}

let finished: { wasm: string };
try {
  finished = await call("wasm.finalize", { wasm: fs.readFileSync(linked).toString("base64") });
} catch (error) {
  fail(`could not prepare ${target} to run: ${error instanceof Error ? error.message : String(error)}`);
} finally {
  fs.unlinkSync(linked);
}
fs.writeFileSync(target, Buffer.from(finished.wasm, "base64"));
fs.chmodSync(target, 0o755);
