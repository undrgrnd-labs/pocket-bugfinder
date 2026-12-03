// One bug hunter. Runs as the main program of its own pocket sandbox: the
// repository under suspicion is mounted at /workspace/repo (a copy of a git
// commit's tree; the host turns edits into a commit afterwards), the bug
// report is /workspace/prompt.md, the compiler is /usr/bin/cc, and the model is
// reachable only through `fetch` (the host injects the key and pins the model).
//
// The model works through tools served here, in the guest: list_files (find),
// grep, read_file, write_file, edit_file, run (any program, cc included),
// post_note, read_board and search_board (a message board every hunter in the
// hunt shares, served by the host), and then, by mode:
//
// - fix (the default): report names commands that check the fix; it's
//   accepted only if they pass on the fixed tree and fail with the original
//   files put back.
// - audit: for code that can't be built or run here (a kernel), the hunter
//   files findings with report_finding, judges the others' with
//   review_finding, and stops with finish.
//
// Everything is traced: /workspace/trace.jsonl gets every model reply, tool
// call and full result as it happens, and /workspace/messages.json the whole
// conversation at the end. log.md is the readable, clipped version.
const fs = await import("node:fs");
const { spawnSync } = await import("node:child_process");

const REPO = "/workspace/repo";
const SCRATCH = "/workspace/scratch";
const LOG = "/workspace/log.md";
const TRACE = "/workspace/trace.jsonl";
const config = JSON.parse(fs.readFileSync("/workspace/config.json", "utf8"));
const prompt = fs.readFileSync("/workspace/prompt.md", "utf8");
fs.mkdirSync(SCRATCH, { recursive: true });
const AUDIT = config.mode === "audit";
const began = Date.now();
fs.writeFileSync(TRACE, "");
const trace = (event) =>
  fs.appendFileSync(TRACE, JSON.stringify({ ms: Date.now() - began, turn: turns + 1, ...event }) + "\n");

const log = (text) => fs.appendFileSync(LOG, text + "\n\n");
fs.writeFileSync(LOG, `# Bug hunt\n\n> ${prompt.trim().split("\n").join("\n> ")}\n\n`);

const clip = (text, n = 6000) =>
  text.length > n ? text.slice(0, n) + `\n...(${text.length - n} more characters cut)` : text;

// Paths are relative to the repository unless absolute.
const resolve = (path) => {
  const full = !path || path === "." ? REPO : path.startsWith("/") ? path : `${REPO}/${path}`;
  const parts = [];
  for (const part of full.split("/")) {
    if (part === "..") parts.pop();
    else if (part && part !== ".") parts.push(part);
  }
  return "/" + parts.join("/");
};
const shown = (path) => (path.startsWith(REPO + "/") ? path.slice(REPO.length + 1) : path);

const SKIP = new Set([".git", "node_modules", "target", "build"]);

// The guest gets a fixed allowance of compute per step, and running out kills
// the whole hunter (no catch sees it, and its traces are lost). Waiting on a
// timer ends the step, and the next starts with a fresh allowance, so long
// loops over the tree pause now and then. It has to be a real wait: a timer
// that's already due, or a host call the host answers at once, runs in the
// same step.
const breathe = () => new Promise((resolve) => setTimeout(resolve, 1));
// Most a single grep reads before it stops and asks for a narrower search.
const GREP_BYTES = 192 * 1024 * 1024;
const GREP_PAUSE_BYTES = 8 * 1024 * 1024;
function* walk(dir, depth, maxDepth) {
  let names;
  try {
    names = fs.readdirSync(dir).sort();
  } catch {
    return;
  }
  for (const name of names) {
    const path = `${dir}/${name}`;
    let stat;
    try {
      stat = fs.statSync(path);
    } catch {
      continue;
    }
    if (stat.isDirectory()) {
      if (SKIP.has(name)) continue;
      yield { path, dir: true };
      if (depth < maxDepth) yield* walk(path, depth + 1, maxDepth);
    } else {
      yield { path, dir: false, size: stat.size };
    }
  }
}

// A shell-style glob (*, **, ?) as a regex over a path relative to the search root.
const globRegex = (glob) =>
  new RegExp(
    "^" +
      glob
        .replace(/[.+^${}()|[\]\\]/g, "\\$&")
        .replace(/\*\*\/?/g, "\u0000")
        .replace(/\*/g, "[^/]*")
        .replace(/\?/g, "[^/]")
        .replace(/\u0000/g, "(?:.*/)?") +
      "$",
  );
const matches = (glob, root, path) => {
  if (!glob) return true;
  const relative = path.slice(root.length + 1);
  const regex = globRegex(glob);
  return regex.test(relative) || (!glob.includes("/") && regex.test(relative.split("/").pop()));
};

// Files edited so far, with what they held before the first edit (null: new).
const originals = new Map();
function remember(path) {
  if (!originals.has(path)) {
    originals.set(path, fs.existsSync(path) ? fs.readFileSync(path, "utf8") : null);
  }
}

function exec(argv, cwd) {
  const [program, ...args] = argv;
  const resolved = program.includes("/") ? resolve(program) : program;
  const ran = spawnSync(resolved, args, { encoding: "utf8", cwd: resolve(cwd ?? ".") });
  return {
    status: ran.status,
    text:
      `$ ${argv.join(" ")}\nexit ${ran.status}${ran.error ? ` (${ran.error})` : ""}\n` +
      (ran.stdout ? `stdout:\n${clip(ran.stdout, 3000)}\n` : "") +
      (ran.stderr ? `stderr:\n${clip(ran.stderr, 3000)}\n` : ""),
  };
}

// Runs each command in order; stops at the first that fails.
function check(commands) {
  const out = [];
  for (const command of commands) {
    const result = exec(command.argv, command.cwd);
    out.push(result.text);
    if (result.status !== 0) return { ok: false, text: out.join("\n") };
  }
  return { ok: true, text: out.join("\n") };
}

// Narrates to the host's live stream; a stream that's not there doesn't matter.
// `extra` is for watchers: `{ tool, path }` for a tool call.
const say = async (kind, text, extra = {}) => {
  try {
    await call("hunt.say", { kind, text: `t${turns + 1} ${text}`, turn: turns + 1, ...extra });
  } catch {}
};

const formatPosts = (posts) =>
  posts.map((p) => `#${p.id} ${p.author}${p.tags?.length ? ` [${p.tags.join(", ")}]` : ""}: ${p.text}`).join("\n\n");

// Models sometimes get stuck saying the same thing over and over in one
// reply. Collapses any run of 4+ back-to-back copies of a phrase (8 to 300
// characters) to one copy and a count; returns the text and whether it did.
function collapseRepeats(text) {
  let looped = false;
  const out = text.replace(/([\s\S]{8,300}?)(?:\s*\1){3,}/g, (run, unit) => {
    looped = true;
    const times = run.split(unit).length - 1;
    return `${unit} [repeated ${times} times]`;
  });
  return { text: out, looped };
}

// The same tool call with the same arguments, made again and again: how many
// times, and the first turn.
const callsMade = new Map();

// Tools whose own effect shows in the stream.
const ANNOUNCES = new Set(["checkpoint", "post_note", "report_finding", "review_finding"]);

// Headlines the hunter gave with checkpoint, for the result.
const checkpoints = [];

// The last board post this hunter has seen; newer posts by others are shown to it between turns.
let seen = 0;

const TOOLS = {
  list_files: {
    description:
      "List files and directories, like find. Paths are relative to the repository root unless absolute.",
    parameters: {
      path: { type: "string", description: "Directory to list (default: the repository root)" },
      glob: { type: "string", description: "Only paths matching this glob, e.g. '*.c' or 'src/**/*.h'" },
      max_depth: { type: "integer", description: "How deep to descend (default 8)" },
    },
    async run({ path, glob, max_depth }) {
      const root = resolve(path);
      const lines = [];
      let seen = 0;
      for (const entry of walk(root, 1, max_depth ?? 8)) {
        if (++seen % 2000 === 0) await breathe();
        if (!matches(glob, root, entry.path)) continue;
        lines.push(entry.dir ? `${shown(entry.path)}/` : `${shown(entry.path)}  (${entry.size} bytes)`);
        if (lines.length >= 500) {
          lines.push("...(more entries cut)");
          break;
        }
      }
      return lines.join("\n") || "(nothing)";
    },
  },
  grep: {
    description: "Search file contents with a JavaScript regular expression, like grep -rn.",
    parameters: {
      pattern: { type: "string", description: "Regular expression" },
      path: { type: "string", description: "File or directory to search (default: the repository root)" },
      glob: { type: "string", description: "Only files matching this glob, e.g. '*.c'" },
      ignore_case: { type: "boolean" },
      context: { type: "integer", description: "Lines of context around each match (default 0)" },
    },
    required: ["pattern"],
    async run({ pattern, path, glob, ignore_case, context }) {
      const regex = new RegExp(pattern, ignore_case ? "i" : "");
      const root = resolve(path);
      const files = fs.statSync(root).isDirectory()
        ? walk(root, 1, 32)
        : [{ path: root, size: fs.statSync(root).size }];
      const out = [];
      let hits = 0;
      let searched = 0;
      let bytes = 0;
      let sincePause = 0;
      let cut = false;
      for (const { path: file, dir, size } of files) {
        if (dir || size >= 1_000_000 || !matches(glob, root, file)) {
          if (++sincePause % 2000 === 0) await breathe();
          continue;
        }
        if (hits >= 200) break;
        if (bytes >= GREP_BYTES) {
          cut = true;
          break;
        }
        if ((sincePause += size) >= GREP_PAUSE_BYTES) {
          sincePause = 0;
          await breathe();
        }
        bytes += size;
        searched += 1;
        const lines = fs.readFileSync(file, "utf8").split("\n");
        lines.forEach((line, i) => {
          if (hits >= 200 || !regex.test(line)) return;
          hits++;
          const from = Math.max(0, i - (context ?? 0));
          const to = Math.min(lines.length - 1, i + (context ?? 0));
          for (let j = from; j <= to; j++) {
            out.push(`${shown(file)}:${j + 1}${j === i ? ":" : "-"} ${lines[j]}`);
          }
          if (context) out.push("--");
        });
      }
      const note = hits >= 200
        ? "\n...(stopped at 200 matches)"
        : cut
          ? `\n...(stopped after searching ${searched} files, ${Math.round(bytes / 1048576)} MB: ` +
            "narrow it with path or glob to search the rest)"
          : "";
      return (out.join("\n") || "(no matches)") + note;
    },
  },
  read_file: {
    description: "Read a file with line numbers.",
    parameters: {
      path: { type: "string" },
      start_line: { type: "integer", description: "First line (default 1)" },
      end_line: { type: "integer", description: "Last line (default: start + 199)" },
    },
    required: ["path"],
    run({ path, start_line, end_line }) {
      const lines = fs.readFileSync(resolve(path), "utf8").split("\n");
      const start = Math.max(1, start_line ?? 1);
      const end = Math.min(lines.length, end_line ?? start + 199);
      const body = lines
        .slice(start - 1, end)
        .map((line, i) => `${String(start + i).padStart(5)}| ${line}`)
        .join("\n");
      return body + (end < lines.length ? `\n...(${lines.length - end} more lines)` : "");
    },
  },
  write_file: {
    description:
      `Create or replace a file. Put throwaway tests in ${SCRATCH}, not the repository; ` +
      "edit repository files only to fix the bug (or to add a regression test).",
    parameters: { path: { type: "string" }, content: { type: "string" } },
    required: ["path", "content"],
    run({ path, content }) {
      const full = resolve(path);
      if (full.startsWith(REPO + "/")) remember(full);
      fs.mkdirSync(full.slice(0, full.lastIndexOf("/")) || "/", { recursive: true });
      fs.writeFileSync(full, content);
      return `wrote ${shown(full)} (${content.length} characters)`;
    },
  },
  edit_file: {
    description: "Replace one exact, unique occurrence of old_text with new_text in a file.",
    parameters: { path: { type: "string" }, old_text: { type: "string" }, new_text: { type: "string" } },
    required: ["path", "old_text", "new_text"],
    run({ path, old_text, new_text }) {
      const full = resolve(path);
      const text = fs.readFileSync(full, "utf8");
      const count = text.split(old_text).length - 1;
      if (count !== 1) {
        return `error: old_text occurs ${count} times in ${shown(full)}; it must occur exactly once`;
      }
      if (full.startsWith(REPO + "/")) remember(full);
      fs.writeFileSync(full, text.replace(old_text, () => new_text));
      return `edited ${shown(full)}`;
    },
  },
  run: {
    description:
      "Run a program (no shell: no pipes, globs or &&). Available: cc (C11 compiler: " +
      "cc [-I dir] [-D name] -o out file.c...), cat, head, tail, and programs you build. " +
      `Write build outputs to ${SCRATCH} (e.g. -o ${SCRATCH}/app), never into the repository. ` +
      "Out-of-bounds memory access usually does NOT crash here, so check results explicitly.",
    parameters: {
      argv: { type: "array", items: { type: "string" }, description: 'e.g. ["cc", "-I", "include", "-o", "/workspace/scratch/t", "src/a.c"]' },
      cwd: { type: "string", description: "Working directory (default: the repository root)" },
    },
    required: ["argv"],
    run({ argv, cwd }) {
      return exec(argv, cwd).text;
    },
  },
  checkpoint: {
    description:
      "Announce where you are, as a one-line headline for the people watching the hunt live: " +
      "call it when you start on an area (looking), form a hypothesis (idea), start checking one " +
      "(testing), prove one (confirmed), rule one out (refuted), or are blocked (stuck). " +
      "It costs nothing and isn't shared with the other hunters; use post_note for them.",
    parameters: {
      stage: { type: "string", enum: ["looking", "idea", "testing", "confirmed", "refuted", "stuck"] },
      summary: { type: "string", description: "One short line, e.g. 'hub_port_reset retries forever on a dead port'" },
    },
    required: ["stage", "summary"],
    async run({ stage, summary }) {
      const line = `${String(stage ?? "note").toUpperCase()}: ${String(summary ?? "").split("\n")[0].slice(0, 200)}`;
      checkpoints.push({ turn: turns + 1, stage, summary });
      await say("checkpoint", line);
      return "noted";
    },
  },
  post_note: {
    description:
      "Post to the board the other hunters on this bug share: a reproduction, a suspect file:line, " +
      "a hypothesis you ruled out, a working check command. Short and concrete; don't post plans.",
    parameters: {
      text: { type: "string" },
      tags: { type: "array", items: { type: "string" }, description: "e.g. ['repro', 'src/words.c']" },
    },
    required: ["text"],
    async run({ text, tags }) {
      const { id } = await call("board.post", { text, tags: tags ?? [] });
      return `posted #${id}`;
    },
  },
  read_board: {
    description: "Read the shared board: posts after id `after` (default: from the start), oldest first.",
    parameters: {
      after: { type: "integer" },
      limit: { type: "integer", description: "At most this many of the newest (default 20)" },
    },
    async run({ after, limit }) {
      const { posts, latest } = await call("board.read", { after: after ?? 0, limit });
      seen = Math.max(seen, latest);
      return formatPosts(posts) || "(no posts)";
    },
  },
  search_board: {
    description: "Search the shared board for posts containing every word of query (any case), newest first.",
    parameters: {
      query: { type: "string" },
      author: { type: "string", description: "Only posts by this hunter, e.g. 'hunter-2'" },
    },
    required: ["query"],
    async run({ query, author }) {
      const { posts } = await call("board.search", { query, author });
      return formatPosts(posts) || "(no matches)";
    },
  },
  report: {
    description:
      "Finish: explain the bug and how you fixed it. Edit the repository files first. " +
      "check is a list of commands (build, then a test) that must all succeed on your fixed " +
      "tree and must fail once your edits are undone; it's how your fix is verified.",
    parameters: {
      summary: { type: "string", description: "One line: what was wrong" },
      root_cause: { type: "string", description: "Where (file:line) and why, with the input that shows it" },
      check: {
        type: "array",
        items: {
          type: "object",
          properties: { argv: { type: "array", items: { type: "string" } }, cwd: { type: "string" } },
          required: ["argv"],
        },
      },
    },
    required: ["summary", "root_cause", "check"],
    run(input) {
      if (originals.size === 0) return "error: edit the repository to fix the bug before reporting";
      if (!Array.isArray(input.check) || input.check.length === 0) return "error: check needs commands";
      const fixed = check(input.check);
      if (!fixed.ok) return `rejected: the check fails on your fixed tree:\n${fixed.text}`;
      const edited = new Map([...originals.keys()].map((path) => [path, fs.readFileSync(path, "utf8")]));
      for (const [path, before] of originals) {
        if (before === null) fs.rmSync(path);
        else fs.writeFileSync(path, before);
      }
      const original = check(input.check);
      for (const [path, after] of edited) fs.writeFileSync(path, after);
      if (original.ok) {
        // That run left whatever it built from the unfixed tree in scratch;
        // build again, so what the hunter runs next has its fix in it.
        check(input.check);
        return (
          `rejected: the check also passes with your edits undone, so it doesn't show the bug:\n${original.text}\n` +
          `(Your edits are back, and the check ran again on them, so what it built is from your fixed tree.)`
        );
      }
      verified = { ...input, files: [...originals.keys()].map(shown), before: original.text, after: fixed.text };
      return "accepted";
    },
  },
};

// Audit mode: findings instead of a verified fix.
const findings = [];
let done = false;
if (AUDIT) {
  delete TOOLS.report;
  TOOLS.report_finding = {
    description:
      "File a bug you found. It goes on the shared board for the other hunters to review. " +
      "Only for a real defect you can point at precisely, with a concrete sequence of events " +
      "that triggers it. Search the board first so you don't file one already there. " +
      "You can keep hunting afterwards.",
    parameters: {
      title: { type: "string", description: "One line: what goes wrong" },
      location: { type: "string", description: "file:line (and function) of the defect" },
      scenario: {
        type: "string",
        description: "The concrete sequence (calls, states, concurrent threads, on-disk contents) that triggers it",
      },
      impact: { type: "string", description: "What ends up wrong, e.g. which on-disk structure is corrupted" },
      evidence: { type: "string", description: "The code that shows it, quoted with line numbers" },
      confidence: { type: "string", enum: ["low", "medium", "high"] },
    },
    required: ["title", "location", "scenario", "impact", "confidence"],
    async run(input) {
      const missing = ["title", "location", "scenario", "impact", "confidence"].filter(
        (field) => typeof input[field] !== "string" || !input[field].trim(),
      );
      if (missing.length) return `error: the finding needs ${missing.join(", ")}`;
      const text =
        `FINDING: ${input.title}\nLocation: ${input.location}\nScenario: ${input.scenario}\n` +
        `Impact: ${input.impact}` + (input.evidence ? `\nEvidence: ${input.evidence}` : "");
      const { id } = await call("board.post", { text, tags: ["finding", input.confidence] });
      findings.push({ id, ...input });
      return `filed as board post #${id}. Keep hunting, review others' findings, or call finish.`;
    },
  };
  TOOLS.review_finding = {
    description:
      "Judge another hunter's finding (by its board post id) after checking it against the code " +
      "yourself. Refute it if the scenario can't happen, citing the code that prevents it.",
    parameters: {
      id: { type: "integer", description: "The finding's board post id" },
      verdict: { type: "string", enum: ["confirm", "refute", "unsure"] },
      reasoning: { type: "string", description: "Why, citing file:line" },
    },
    required: ["id", "verdict", "reasoning"],
    async run({ id, verdict, reasoning }) {
      const { posts } = await call("board.read", { id });
      const target = posts[0];
      if (!target?.tags.includes("finding")) return `error: post #${id} is not a finding`;
      const { id: posted } = await call("board.post", {
        text: `REVIEW of #${id} (${verdict}): ${reasoning}`,
        tags: ["review", `#${id}`, verdict],
      });
      return `posted review #${posted}`;
    },
  };
  TOOLS.finish = {
    description: "Stop hunting. Call it when you have filed what you found, or are sure there is nothing more.",
    parameters: { notes: { type: "string", description: "What you covered and ruled out" } },
    run({ notes }) {
      done = notes ?? "";
      return "finished";
    },
  };
}

const tools = Object.entries(TOOLS).map(([name, tool]) => ({
  type: "function",
  function: {
    name,
    description: tool.description,
    parameters: { type: "object", properties: tool.parameters, required: tool.required ?? [] },
  },
}));

// How the prompt names the others, by how many hunters there are.
const others = (() => {
  const count = (config.agents ?? 1) - 1;
  if (count <= 0) return "No other hunters";
  return count === 1 ? "One other hunter" : `${count} other hunters`;
})();

// What a hunter is told about its turn budget before a turn, by turns left:
// how many it has, every 10 turns; to hurry with 10 left; and, auditing, to
// decide on its suspect at halfway.
function budgetNote(left) {
  const total = config.max_turns;
  const used = total - left;
  const hurry = left === 10 && total > 10;
  const halfway = AUDIT && left === Math.floor(total / 2) && total >= 20;
  const tick = used > 0 && used % 10 === 0;
  if (!hurry && !halfway && !tick) return null;
  const count = `${left} turns left (${used} of ${total} used).`;
  if (hurry) {
    return AUDIT
      ? `${count} Hurry up: don't start anything new. File what you have now with report_finding ` +
          `(say how sure you are in confidence), post leads you couldn't finish with post_note, ` +
          `then call finish with your notes. A hunt that ends with nothing filed loses everything you read.`
      : `${count} Hurry up: get your fix in and call report with a check that fails before it ` +
          `and passes after.`;
  }
  if (halfway) {
    return (
      `${count} Halfway: if you have a suspect, stop reading around it and decide: file it with ` +
      `report_finding (low or medium confidence is fine if the scenario is concrete) or post it ` +
      `as a lead with post_note. Then pick the next one.`
    );
  }
  return count;
}

const AUDIT_SYSTEM = `You are an expert reviewer auditing a C code base at ${REPO} in a sandbox.
You've been asked to find a real defect. This code can't be built or run here (it needs its own
headers and toolchain), so you work from the source: list_files, grep and read_file. You can still
write a small user-space C program in ${SCRATCH} and build it with cc to check arithmetic or a
state machine you've modelled.
Be rigorous. Most suspicious-looking code is correct: before you file, find the callers, the locks
held, the flags checked and the error paths, and try to prove yourself wrong. File only defects with
a concrete triggering scenario (report_finding); a vague "might" is not a finding.
${others} audit the same code, each starting from a different area. Post useful leads
with post_note. Their findings are shown to you as they're filed: check them against the code and
judge them with review_finding. A careful refutation is as valuable as a finding.
People are watching the hunt live: call checkpoint with a one-line headline whenever your focus
changes (looking at a new area, a new idea, testing it, confirmed, refuted, stuck).
You have ${config.max_turns} turns, and reading costs them fast: don't spend them all reading. Once
you have a suspect, chase it to a verdict, then file it (report_finding, with an honest confidence)
or post it as a lead and move on. You'll be told as your turns run out. Call finish when you're done.`;

const SYSTEM = `You are a careful debugger working in a sandbox on a C repository at ${REPO}.
Someone reported a problem. Find its root cause, fix it with the smallest change, and prove the fix.
Work like an engineer: look around (list_files, grep, read_file), reproduce the problem by building and
running code (run), form a hypothesis, test it, fix the code (edit_file), then call report with a
check that fails before your fix and passes after. Keep scratch files in ${SCRATCH}.
Other hunters work on the same report in their own copies of the repository. Share what would save them
time with post_note (a reproduction, the suspect line, a dead end); new posts from them are shown to you
as they arrive, and read_board/search_board look back. Verify what they claim before you rely on it.
People are watching: call checkpoint with a one-line headline whenever your focus changes.
Be efficient: you have ${config.max_turns} turns.`;

const listing = await TOOLS.list_files.run({ max_depth: 3 });
// What the repository held at the start: anything else a program left in it
// (a binary cc built, say) is swept out at the end so it stays out of the patch.
const startingFiles = new Set();
let walked = 0;
for (const entry of walk(REPO, 1, 64)) {
  if (!entry.dir) startingFiles.add(entry.path);
  if (++walked % 5000 === 0) await breathe();
}
const focus = config.focus?.length
  ? `\n\nYour area: start with ${config.focus.join(", ")}. Others cover the rest; ` +
    "follow the code into other files where it leads."
  : "";
const messages = [
  { role: "system", content: AUDIT ? AUDIT_SYSTEM : SYSTEM },
  {
    role: "user",
    content: `${AUDIT ? "Task" : "Problem report"}:\n${prompt}${focus}\n\nRepository files:\n${listing}`,
  },
];

// What's sent: the whole conversation, except that tool results older than
// the last KEEP are cut short (they're still in the trace).
const KEEP = 16;
function view() {
  const toolAt = messages.flatMap((m, i) => (m.role === "tool" ? [i] : []));
  const old = new Set(toolAt.slice(0, Math.max(0, toolAt.length - KEEP)));
  return messages.map((m, i) =>
    old.has(i) && m.content.length > 400
      ? { ...m, content: m.content.slice(0, 300) + `\n...(older result trimmed: ${m.content.length} characters; call again if you need it)` }
      : m,
  );
}
const usage = { calls: 0, prompt_tokens: 0, completion_tokens: 0, cost: 0 };

async function ask() {
  const response = await fetch("https://openrouter.ai/api/v1/chat/completions", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      model: "pinned-by-host",
      messages: view(),
      tools,
      tool_choice: "auto",
      max_tokens: 6000,
      temperature: 0.2,
      usage: { include: true },
    }),
  });
  const reply = JSON.parse(await response.text());
  if (!response.ok || reply.error) {
    const status = response.ok ? reply.error?.code : response.status;
    const failure = new Error(`model call failed (${status}): ${JSON.stringify(reply).slice(0, 300)}`);
    // A bad key or a refused request won't fix itself; rate limits and 5xx might.
    failure.fatal = status >= 400 && status < 500 && status !== 429;
    throw failure;
  }
  trace({
    event: "reply",
    message: reply.choices?.[0]?.message,
    usage: reply.usage,
    id: reply.id,
    provider: reply.provider,
  });
  usage.calls += 1;
  usage.prompt_tokens += reply.usage?.prompt_tokens ?? 0;
  usage.completion_tokens += reply.usage?.completion_tokens ?? 0;
  usage.cost += reply.usage?.cost ?? 0;
  return reply.choices[0].message;
}

let verified = null;
let turns = 0;
let error = null;
let failures = 0;
// Replies that got stuck repeating themselves.
let loops = 0;
for (; turns < config.max_turns && !verified && done === false; turns++) {
  const note = budgetNote(config.max_turns - turns);
  if (note) {
    trace({ event: "budget", note });
    log(`### Budget\n\n${note}`);
    messages.push({ role: "user", content: note });
  }
  let message;
  try {
    message = await ask();
  } catch (e) {
    error = String(e).slice(0, 500);
    trace({ event: "error", error: String(e) });
    await say("talk", `(model call failed: ${String(e).slice(0, 200)})`);
    log(`## Turn ${turns + 1}: error\n\n${error}`);
    if (e.fatal || ++failures >= 3) break;
    continue;
  }
  // The trace has the reply as it came; the history (and the stream) get the
  // loop collapsed, since feeding a loop back to the model feeds the loop.
  const { text: content, looped } = collapseRepeats(message.content ?? "");
  messages.push({ role: "assistant", content, tool_calls: message.tool_calls });
  log(`## Turn ${turns + 1}\n\n${content}`);
  if (content.trim()) await say("talk", (looped ? "(stuck repeating itself) " : "") + content.trim());
  if (looped) {
    loops += 1;
    trace({ event: "loop", collapsed: content });
  }
  if (looped && !message.tool_calls?.length) {
    messages.push({
      role: "user",
      content:
        "Your last message got stuck repeating the same words. Don't narrate: make your next " +
        "tool call, or if you're stuck, call checkpoint with stage 'stuck' and try a different area.",
    });
    continue;
  }
  if (!message.tool_calls?.length) {
    messages.push({
      role: "user",
      content: AUDIT
        ? "Use the tools: keep auditing, file what you find with report_finding, or call finish."
        : "Use the tools. Call report once your fix is in and checked.",
    });
    continue;
  }
  for (const callRequest of message.tool_calls) {
    const name = callRequest.function?.name;
    let result;
    let input;
    try {
      input = JSON.parse(callRequest.function?.arguments || "{}");
      log(`**${name}** \`${JSON.stringify(input).slice(0, 400)}\``);
      // These announce themselves (a headline or a board post), so a "runs"
      // line for them would only repeat it.
      if (!ANNOUNCES.has(name)) {
        const path = typeof input?.path === "string" ? input.path : undefined;
        await say("tool", `${name} ${JSON.stringify(input).slice(0, 200)}`, { tool: name, path });
      }
      result = TOOLS[name] ? String(await TOOLS[name].run(input)) : `error: no tool named ${name}`;
      const key = `${name} ${JSON.stringify(input)}`;
      const made = callsMade.get(key) ?? { times: 0, turn: turns + 1 };
      made.times += 1;
      callsMade.set(key, made);
      if (made.times >= 3 && !ANNOUNCES.has(name)) {
        result =
          `(note: you've made this exact call ${made.times} times, first at turn ${made.turn}. ` +
          `If you're going in circles, try something else.)\n` + result;
      }
    } catch (e) {
      result = `error: ${e}`;
    }
    trace({ event: "tool", name, input: input ?? callRequest.function?.arguments, result });
    log("```\n" + clip(result, 2000) + "\n```");
    messages.push({ role: "tool", tool_call_id: callRequest.id, content: clip(result, 8000) });
  }
  if (verified || done !== false) break;
  // Show what the others posted since this hunter last looked.
  const { posts, latest, skipped } = await call("board.read", { after: seen, others_only: true, limit: 12 });
  if (posts.length) {
    trace({ event: "board", posts, skipped });
    const more = skipped ? `\n\n(${skipped} earlier posts not shown: read_board after ${seen} to see them)` : "";
    const text = formatPosts(posts) + more;
    log(`### Board\n\n${text}`);
    messages.push({ role: "user", content: clip(`New on the board:\n${text}`, 6000) });
  }
  seen = Math.max(seen, latest);
}

const swept = [];
walked = 0;
for (const entry of walk(REPO, 1, 64)) {
  if (++walked % 5000 === 0) await breathe();
  if (!entry.dir && !startingFiles.has(entry.path) && !originals.has(entry.path)) {
    fs.rmSync(entry.path);
    swept.push(shown(entry.path));
  }
}
if (swept.length) log(`Removed files programs left in the repository: ${swept.join(", ")}`);

if (verified) {
  await call("board.post", {
    text: `Verified fix: ${verified.summary}\nRoot cause: ${verified.root_cause}\nFiles: ${verified.files.join(", ")}`,
    tags: ["verified"],
  });
}

fs.writeFileSync("/workspace/messages.json", JSON.stringify(messages, null, 1));
trace({ event: "end", turns, usage, error });
await say("end", `${turns} turns${error ? `, stopped: ${error.slice(0, 200)}` : ""}`);

({
  turns,
  verified,
  findings: AUDIT ? findings : undefined,
  finished: AUDIT ? done : undefined,
  usage,
  error,
  checkpoints,
  loops,
  edited: [...originals.keys()].map(shown),
  swept,
});
