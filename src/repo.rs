//! The repository under suspicion: read from git into a pocket filesystem
//! that every hunter gets a copy of, and each hunter's edits turned back into
//! a git commit.
//!
//! [`Base`] loads a commit's tree into one [`MemoryStore`], once per hunt, and
//! commits it there as a version. [`Base::checkout`] gives a hunter its own
//! [`Memory`] working tree over that version: hunters share the files until
//! one of them writes. When a hunter is done, [`Base::commit`] walks its tree,
//! compares it with the base, and writes what changed as a git commit whose
//! parent is the base, through git's own plumbing on a scratch index; the
//! repository's working tree and index are never touched. [`Repo::land`] puts
//! that commit at a reference.
//!
//! Everything goes through the `git` command, so a repository is anything
//! git can read, and the commits are real ones: `git show`, `git diff` and
//! `git cherry-pick` work on them.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use pocket_abi::{Kind, MountCaps, SysError, SysResult};
use pocket_sandbox::Sandbox;
use pocket_vfs::{FILE_READ_CHUNK, FileSystem, Memory, MemoryStore, NodeId, Version};
use sha1::{Digest, Sha1};

/// Who the commits a hunt makes are by.
const AUTHOR: (&str, &str) = ("pocket-bugfinder", "bugfinder@localhost");

/// Where the base is mounted while it's committed, in a sandbox of its own.
const MOUNT: &str = "/repo";

/// Most entries asked for in one `readdir`.
const PAGE: u32 = 1024;

fn failed(what: &str, error: impl std::fmt::Display) -> SysError {
  SysError::invalid(format!("{what}: {error}"))
}

/// A git repository on the host.
#[derive(Debug, Clone)]
pub struct Repo {
  dir: PathBuf,
}

/// A file in a tree: its git mode and blob id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
  /// `100644`, `100755` or `120000` (a symlink, whose blob is its target).
  pub mode: String,
  pub oid: String,
}

impl Repo {
  /// The repository at `dir`, which must be one git recognizes.
  pub fn open(dir: impl Into<PathBuf>) -> SysResult<Self> {
    let repo = Self { dir: dir.into() };
    repo.git(&["rev-parse", "--git-dir"], None)?;
    Ok(repo)
  }

  pub fn dir(&self) -> &Path {
    &self.dir
  }

  /// Fetches `reference` (a branch, tag, commit or `HEAD`) from `url` into a
  /// bare repository at `dir`, making it first if it isn't there, and returns
  /// that repository and the commit. Only that commit comes, without its
  /// history: a hunt needs the one tree. Fetching into the same `dir` again
  /// reuses the objects it already has.
  pub fn fetch(dir: &Path, url: &str, reference: &str) -> SysResult<(Self, String)> {
    if !dir.join("HEAD").exists() {
      std::fs::create_dir_all(dir).map_err(|error| failed("making the cache", error))?;
      let init = Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(dir)
        .output()
        .map_err(|error| failed("running git init", error))?;
      if !init.status.success() {
        return Err(failed(
          "git init",
          String::from_utf8_lossy(&init.stderr).trim(),
        ));
      }
    }
    let repo = Self::open(dir)?;
    // `--depth` needs a URL: a plain path would fetch the whole history.
    let url = if Path::new(url).is_dir() {
      let path = Path::new(url)
        .canonicalize()
        .map_err(|error| failed(url, error))?;
      format!("file://{}", path.display())
    } else {
      url.to_owned()
    };
    repo
      .git(
        &[
          "fetch",
          "--quiet",
          "--depth",
          "1",
          "--no-tags",
          &url,
          reference,
        ],
        None,
      )
      .map_err(|error| failed(&format!("fetching {reference} from {url}"), error))?;
    let commit = repo
      .resolve("FETCH_HEAD")?
      .ok_or_else(|| SysError::invalid(format!("{url} has no commit {reference}")))?;
    // Keep it from git's garbage collector between hunts.
    repo.git(&["update-ref", "refs/bugfinder/fetched", &commit], None)?;
    Ok((repo, commit))
  }

  /// The commit `reference` names, such as `HEAD` or `refs/heads/main`, or
  /// `None` if it names none.
  pub fn resolve(&self, reference: &str) -> SysResult<Option<String>> {
    let spec = format!("{reference}^{{commit}}");
    match self.git(&["rev-parse", "--verify", "--quiet", &spec], None) {
      Ok(oid) => Ok(Some(String::from_utf8_lossy(&oid).trim().to_owned())),
      Err(_) => Ok(None),
    }
  }

  /// Every file in `commit`'s tree under `dirs` (all of it if empty), by
  /// path, with its size. Submodules are left out: there's nothing to read.
  pub fn files(
    &self,
    commit: &str,
    dirs: &[String],
  ) -> SysResult<BTreeMap<String, (Entry, u64)>> {
    let mut args = vec!["ls-tree", "-r", "-z", "-l", "--full-tree", commit, "--"];
    args.extend(dirs.iter().map(String::as_str));
    let listing = self.git(&args, None)?;
    let mut files = BTreeMap::new();
    // "<mode> <type> <oid> <size>\t<path>\0"
    for record in listing
      .split(|byte| *byte == 0)
      .filter(|record| !record.is_empty())
    {
      let record = String::from_utf8_lossy(record);
      let Some((meta, path)) = record.split_once('\t') else {
        continue;
      };
      let mut fields = meta.split_whitespace();
      let (Some(mode), Some("blob"), Some(oid), Some(size)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
      else {
        continue;
      };
      let entry = Entry {
        mode: mode.to_owned(),
        oid: oid.to_owned(),
      };
      files.insert(path.to_owned(), (entry, size.parse().unwrap_or(0)));
    }
    Ok(files)
  }

  /// The contents of each blob in `oids`, in order, read in one `git
  /// cat-file` process.
  pub fn blobs(&self, oids: &[&str]) -> SysResult<Vec<Vec<u8>>> {
    let mut child = Command::new("git")
      .arg("-C")
      .arg(&self.dir)
      .args(["cat-file", "--batch"])
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .spawn()
      .map_err(|error| failed("running git cat-file", error))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let requests: String = oids.iter().map(|oid| format!("{oid}\n")).collect();
    // Writing on a thread of its own: git answers as it reads, and a full
    // pipe either way would stall both.
    let writer = std::thread::spawn(move || stdin.write_all(requests.as_bytes()));
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut blobs = Vec::with_capacity(oids.len());
    let mut header = String::new();
    for oid in oids {
      header.clear();
      stdout
        .read_line(&mut header)
        .map_err(|error| failed("reading git cat-file", error))?;
      // "<oid> <type> <size>\n", or "<oid> missing\n"
      let size: usize = header
        .split_whitespace()
        .nth(2)
        .and_then(|size| size.parse().ok())
        .ok_or_else(|| failed("git cat-file", format!("{oid}: {}", header.trim())))?;
      let mut blob = vec![0; size + 1];
      stdout
        .read_exact(&mut blob)
        .map_err(|error| failed("reading git cat-file", error))?;
      blob.pop(); // the newline after each object
      blobs.push(blob);
    }
    drop(stdout);
    let _ = writer.join();
    let _ = child.wait();
    Ok(blobs)
  }

  /// Writes `bytes` to the object database as a blob, returning its id.
  pub fn write_blob(&self, bytes: &[u8]) -> SysResult<String> {
    let oid = self.git(&["hash-object", "-w", "--stdin"], Some(bytes))?;
    Ok(String::from_utf8_lossy(&oid).trim().to_owned())
  }

  /// Makes a commit with `parent`'s tree, changed by `changes` (a path and
  /// its new entry, or `None` to delete it), and returns it. The working
  /// tree and the repository's own index are left alone.
  pub fn commit(
    &self,
    parent: &str,
    changes: &BTreeMap<String, Option<Entry>>,
    message: &str,
  ) -> SysResult<String> {
    let scratch = tempfile::tempdir().map_err(|error| failed("temp dir", error))?;
    let index = scratch.path().join("index");
    let with_index = |args: &[&str], input: Option<&[u8]>| {
      self.run(args, input, &[("GIT_INDEX_FILE", index.as_os_str())])
    };
    with_index(&["read-tree", parent], None)?;
    let mut info = Vec::new();
    for (path, entry) in changes {
      match entry {
        Some(entry) => {
          info.extend(format!("{} {}\t{path}\0", entry.mode, entry.oid).bytes())
        }
        None => info.extend(format!("0 {}\t{path}\0", "0".repeat(40)).bytes()),
      }
    }
    with_index(&["update-index", "-z", "--index-info"], Some(&info))?;
    let tree = with_index(&["write-tree"], None)?;
    let tree = String::from_utf8_lossy(&tree).trim().to_owned();
    let (name, email) = AUTHOR;
    let identity = [
      ("GIT_AUTHOR_NAME", name.as_ref()),
      ("GIT_AUTHOR_EMAIL", email.as_ref()),
      ("GIT_COMMITTER_NAME", name.as_ref()),
      ("GIT_COMMITTER_EMAIL", email.as_ref()),
    ];
    let commit = self.run(
      &["commit-tree", &tree, "-p", parent, "-F", "-"],
      Some(message.as_bytes()),
      &identity,
    )?;
    Ok(String::from_utf8_lossy(&commit).trim().to_owned())
  }

  /// Points `reference` at `commit`.
  pub fn land(&self, commit: &str, reference: &str) -> SysResult<()> {
    self.git(&["update-ref", reference, commit], None).map(drop)
  }

  /// `git diff` from `from` to `to`.
  pub fn diff(&self, from: &str, to: &str) -> SysResult<String> {
    let diff = self.git(&["diff", from, to], None)?;
    Ok(String::from_utf8_lossy(&diff).into_owned())
  }

  fn git(&self, args: &[&str], input: Option<&[u8]>) -> SysResult<Vec<u8>> {
    self.run(args, input, &[])
  }

  fn run(
    &self,
    args: &[&str],
    input: Option<&[u8]>,
    env: &[(&str, &std::ffi::OsStr)],
  ) -> SysResult<Vec<u8>> {
    let mut command = Command::new("git");
    command
      .arg("-C")
      .arg(&self.dir)
      .args(args)
      .envs(env.iter().copied())
      .stdin(if input.is_some() {
        Stdio::piped()
      } else {
        Stdio::null()
      })
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    let what = format!("git {}", args.first().copied().unwrap_or_default());
    let mut child = command.spawn().map_err(|error| failed(&what, error))?;
    let writer = input.map(|input| {
      let mut stdin = child.stdin.take().expect("piped stdin");
      let input = input.to_vec();
      std::thread::spawn(move || stdin.write_all(&input))
    });
    let output = child
      .wait_with_output()
      .map_err(|error| failed(&what, error))?;
    if let Some(writer) = writer {
      let _ = writer.join();
    }
    if !output.status.success() {
      return Err(failed(
        &what,
        String::from_utf8_lossy(&output.stderr).trim(),
      ));
    }
    Ok(output.stdout)
  }
}

/// A commit's tree, loaded into a pocket filesystem for hunters to check out.
#[derive(Debug, Clone)]
pub struct Base {
  repo: Repo,
  commit: String,
  files: BTreeMap<String, Entry>,
  store: MemoryStore,
  version: Version,
}

impl Base {
  /// Loads `commit`'s files from `repo`.
  pub fn load(repo: &Repo, commit: &str) -> SysResult<Self> {
    let files: BTreeMap<String, Entry> = repo
      .files(commit, &[])?
      .into_iter()
      .map(|(path, (entry, _))| (path, entry))
      .collect();
    let store = MemoryStore::new(MountCaps::SCRATCH);
    let tree = Arc::new(store.open());
    let oids: Vec<&str> = files.values().map(|entry| entry.oid.as_str()).collect();
    let blobs = repo.blobs(&oids)?;
    for ((path, entry), bytes) in files.iter().zip(blobs) {
      write(&tree, path, entry, bytes)?;
    }
    // A commit in a sandbox of its own makes the tree a version that
    // working trees can check out.
    let sandbox = Sandbox::builder()
      .mount_shared(MOUNT, tree.clone())
      .build()?;
    let manifest = sandbox.commit()?;
    let version = manifest
      .version(MOUNT)
      .cloned()
      .ok_or_else(|| failed("loading the repository", "the commit kept no version"))?;
    Ok(Self {
      repo: repo.clone(),
      commit: commit.to_owned(),
      files,
      store,
      version,
    })
  }

  /// The repository this came from.
  pub fn repo(&self) -> &Repo {
    &self.repo
  }

  /// The commit this is.
  pub fn commit_id(&self) -> &str {
    &self.commit
  }

  /// A working tree of the base for one hunter, sharing its files.
  pub fn checkout(&self) -> SysResult<Arc<Memory>> {
    self.store.checkout(Some(&self.version)).map(Arc::new)
  }

  /// What `tree` changed from the base, by path: a new entry, or `None` for
  /// a file it deleted. New contents are written to the repository as
  /// blobs.
  pub fn changes(&self, tree: &Memory) -> SysResult<BTreeMap<String, Option<Entry>>> {
    let mut now = BTreeMap::new();
    walk(tree, tree.root(), "", &mut now)?;
    let mut changes = BTreeMap::new();
    for (path, (mode, bytes)) in &now {
      let oid = blob_id(bytes);
      let entry = Entry {
        mode: mode.clone(),
        oid,
      };
      if self.files.get(path) != Some(&entry) {
        self.repo.write_blob(bytes)?;
        changes.insert(path.clone(), Some(entry));
      }
    }
    for path in self.files.keys().filter(|path| !now.contains_key(*path)) {
      changes.insert(path.clone(), None);
    }
    Ok(changes)
  }

  /// `tree` as a commit on top of the base with `message`, or `None` if it
  /// changed nothing.
  pub fn commit(&self, tree: &Memory, message: &str) -> SysResult<Option<String>> {
    let changes = self.changes(tree)?;
    if changes.is_empty() {
      return Ok(None);
    }
    self.repo.commit(&self.commit, &changes, message).map(Some)
  }
}

/// Git's id for a blob holding `bytes`.
pub fn blob_id(bytes: &[u8]) -> String {
  let mut hasher = Sha1::new();
  hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
  hasher.update(bytes);
  hasher
    .finalize()
    .iter()
    .map(|byte| format!("{byte:02x}"))
    .collect()
}

/// Writes one file of the base into `tree`, making its directories.
fn write(tree: &Memory, path: &str, entry: &Entry, bytes: Vec<u8>) -> SysResult<()> {
  let mut dir = tree.root();
  let mut parts: Vec<&str> = path.split('/').collect();
  let name = parts.pop().unwrap_or_default();
  for part in parts {
    dir = tree
      .create(dir, part, Kind::Directory, 0o755, false)
      .wait()?;
  }
  match entry.mode.as_str() {
    "120000" => {
      let target = String::from_utf8_lossy(&bytes).into_owned();
      tree.symlink(dir, name, &target).wait().map(drop)
    }
    mode => {
      let mode = if mode == "100755" { 0o755 } else { 0o644 };
      let file = tree.create(dir, name, Kind::File, mode, true).wait()?;
      tree.write(file, 0, bytes).wait().map(drop)
    }
  }
}

/// Every file and symlink under `dir`, by path: its git mode and contents.
fn walk(
  tree: &Memory,
  dir: NodeId,
  prefix: &str,
  out: &mut BTreeMap<String, (String, Vec<u8>)>,
) -> SysResult<()> {
  let mut cursor = None;
  loop {
    let (entries, next) = tree.readdir(dir, cursor, PAGE).wait()?;
    for entry in entries {
      let path = if prefix.is_empty() {
        entry.name.clone()
      } else {
        format!("{prefix}/{}", entry.name)
      };
      let node = tree.lookup(dir, &entry.name).wait()?;
      match entry.kind {
        Kind::Directory => walk(tree, node, &path, out)?,
        Kind::Symlink => {
          let target = tree.readlink(node).wait()?;
          out.insert(path, ("120000".to_owned(), target.into_bytes()));
        }
        Kind::File => {
          let metadata = tree.getattr(node).wait()?;
          let mode = if metadata.mode & 0o111 != 0 {
            "100755"
          } else {
            "100644"
          };
          out.insert(path, (mode.to_owned(), read(tree, node, metadata.size)?));
        }
        Kind::Pipe | Kind::Stream => {}
      }
    }
    match next {
      Some(next) => cursor = Some(next),
      None => return Ok(()),
    }
  }
}

fn read(tree: &Memory, node: NodeId, size: u64) -> SysResult<Vec<u8>> {
  let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
  while (bytes.len() as u64) < size {
    let chunk = tree
      .read(node, bytes.len() as u64, FILE_READ_CHUNK)
      .wait()?;
    if chunk.is_empty() {
      break;
    }
    bytes.extend_from_slice(&chunk);
  }
  Ok(bytes)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn blob_ids_match_git() {
    // `printf 'hello\n' | git hash-object --stdin`
    assert_eq!(
      blob_id(b"hello\n"),
      "ce013625030ba8dba906f756967f9e9ca394464a"
    );
    assert_eq!(blob_id(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
  }
}
