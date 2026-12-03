# pocket-bugfinder

A fleet of LLM bug hunters on a git repository. Each hunter runs in its own
[pocket](https://github.com/undrgrnd-labs/pocket) sandbox with the repository,
a C compiler and a model it can reach only through `fetch`. Hunters explore the
code, reproduce the bug by building and running it, fix it, and prove the fix
with a check that fails before and passes after. A shared message board lets
them post what they learn and read each other's notes. Each hunter's edits come
back as a real git commit, landed at `refs/bugfinder/<run>/hunter-<n>`, and as
a patch.

For code that can't be built here, such as a kernel, `--audit` switches the
hunters to filing findings on the board and reviewing each other's;
`findings.md` collects them, ranked by review. `reports/` holds two write-ups
of Linux ext4 bugs that audits found.

## Running a hunt

You need Rust (the toolchain in `rust-toolchain.toml`), `git`, Binaryen's
`wasm-opt` on `PATH`, and an `OPENROUTER_API_KEY` in the environment or in a
`.env` file in this directory or one above it.

```sh
scripts/make-sample.sh /tmp/textkit
cargo run --release -- --repo /tmp/textkit --task "Figure out why it can't reverse the strings"
```

`--repo` takes a local repository's path, or `git:<url>` to fetch one. Only
the commit you hunt on is fetched, into a cache under `~/.cache/pocket-bugfinder`
(or `$XDG_CACHE_HOME`), and the hunters' commits land there. `--folder`, as
many times as you like, deals the source files under those directories out
to the hunters, so they spread out instead of all starting at the top:

```sh
cargo run --release -- --repo git:https://github.com/owner/project \
  --folder src/parser/ --folder src/lexer/ --agents 6 \
  --task "Find the crash on deeply nested input and fix it"
```

`scripts/fetch-linux.sh <dir>` makes a small repository of Linux's ext4, jbd2
and block layer to audit:

```sh
scripts/fetch-linux.sh /tmp/linux-ext4
cargo run --release -- --repo /tmp/linux-ext4 --task-file prompt.md --audit --agents 10 --folder fs/ext4
```

To use a model server other than OpenRouter, give `--endpoint` its OpenAI-compatible
chat completions URL and `--model` its model name, with its key in
`BUGFINDER_API_KEY`.

Each run writes to `runs/bugfinder-<id>/`: every hunter's readable log,
full trace and conversation, the board, `results.json`, the patches,
`stream.log` (`tail -f` it to follow every tool call), and `events.jsonl`,
which `--tui` and `pocket-bugfinder watch <run-dir>` show as a live or
replayed terminal view. `src/main.rs` lists every flag.

## How it's built

pocket provides the sandbox kernel, the QuickJS and WASI engines, and the
HTTP network. This crate adds what a hunt needs on top:

- `machine`: a hunter's sandbox, and the launcher that runs what its agent
  spawns: `#!/usr/bin/env node` scripts in the QuickJS engine and WASI
  modules in pocket-wasi, each on its own thread. Modules are compiled once
  per hunt. Programs a hunter builds get a fuel limit, so an endless loop
  fails instead of hanging the hunt.
- `repo`: loads a commit's tree from git into a pocket `Memory` store once,
  and gives each hunter a working tree that shares its files until it
  writes. Afterwards it diffs the hunter's tree against the base and writes a
  commit with git's plumbing on a scratch index, so the repository's own
  working tree and index are never touched.
- `cc`: xcc's `wcc` built for WASI (`cc/wcc.wasm`), its libc
  (`cc/sysroot`), the `cc` driver script (`cc/bin/cc`, from `cc/cc.ts`), and
  the host's `wasm.finalize` tool, which asyncifies what wcc links so
  pocket-wasi can run it. `cc/build.sh` and `cc/build-script.sh` rebuild the
  committed artifacts.
- `host`, `board`, `stream`: the tools a hunter calls on the host (the board,
  narration, `wasm.finalize`), the board itself, and the run's log and event
  stream.
- `hunt`: boots the machines, runs every agent at once, and collects traces,
  commits and patches.
- `watch`: the terminal view.
- `src/agent.js`: the agent each hunter runs.

## Tests

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The hunt tests (`tests/hunt.rs`) run whole hunts on the sample repository with
a scripted model in place of OpenRouter: the tools, the compiler, the
before-and-after check, the git commit and the patch are all real.
`tests/cc.rs` compiles and runs C in a sandbox, and `tests/repo.rs` takes a
commit through a pocket filesystem and back.

## License

MIT or Apache-2.0, at your option.
