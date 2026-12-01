//! A commit's tree goes into a pocket filesystem and comes back as a commit:
//! modes, symlinks, edits and deletions survive, and an untouched tree makes
//! no commit.

use std::path::Path;
use std::process::Command;

use pocket_abi::{Kind, RemoveKind};
use pocket_bugfinder::repo::{Base, Repo};
use pocket_vfs::{Attr, FileSystem, Memory};

fn git(dir: &Path, args: &[&str]) -> String {
  let output = Command::new("git")
    .arg("-C")
    .arg(dir)
    .args(args)
    .output()
    .expect("git");
  assert!(
    output.status.success(),
    "git {args:?}: {}",
    String::from_utf8_lossy(&output.stderr)
  );
  String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A repository with a plain file, an executable, a symlink and a file to
/// delete, in one commit.
fn repository(dir: &Path) {
  std::fs::create_dir_all(dir.join("bin")).expect("mkdir");
  std::fs::write(dir.join("a.txt"), "alpha\n").expect("write");
  std::fs::write(dir.join("bin/run.sh"), "#!/bin/sh\necho run\n").expect("write");
  std::fs::write(dir.join("gone.txt"), "soon gone\n").expect("write");
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
      dir.join("bin/run.sh"),
      std::fs::Permissions::from_mode(0o755),
    )
    .expect("chmod");
    std::os::unix::fs::symlink("a.txt", dir.join("link")).expect("symlink");
  }
  git(dir, &["init", "-q", "-b", "main"]);
  git(dir, &["add", "."]);
  git(
    dir,
    &[
      "-c",
      "user.name=t",
      "-c",
      "user.email=t@example.invalid",
      "commit",
      "-qm",
      "base",
    ],
  );
}

fn node(tree: &Memory, name: &str) -> u64 {
  tree.lookup(tree.root(), name).wait().expect(name)
}

#[test]
fn a_hunters_tree_becomes_a_commit_on_the_base() {
  let scratch = tempfile::tempdir().expect("tempdir");
  let dir = scratch.path();
  repository(dir);
  let repo = Repo::open(dir).expect("open");
  let head = repo.resolve("HEAD").expect("resolve").expect("a commit");
  assert_eq!(repo.resolve("refs/heads/nope").expect("resolve"), None);
  let base = Base::load(&repo, &head).expect("load");

  // Untouched, there's nothing to commit.
  let untouched = base.checkout().expect("checkout");
  assert_eq!(base.commit(&untouched, "nothing").expect("commit"), None);

  let tree = base.checkout().expect("checkout");
  let a = node(&tree, "a.txt");
  tree
    .setattr(
      a,
      Attr {
        size: Some(0),
        ..Attr::default()
      },
    )
    .wait()
    .expect("truncate");
  tree.write(a, 0, b"beta\n".to_vec()).wait().expect("write");
  tree
    .unlink(tree.root(), "gone.txt", RemoveKind::File)
    .wait()
    .expect("unlink");
  let new = tree
    .create(tree.root(), "new.txt", Kind::File, 0o644, true)
    .wait()
    .expect("create");
  tree.write(new, 0, b"new\n".to_vec()).wait().expect("write");
  // Another working tree over the same base doesn't see any of it.
  assert_eq!(base.commit(&untouched, "nothing").expect("commit"), None);

  let commit = base
    .commit(&tree, "hunter-0: edits\n")
    .expect("commit")
    .expect("a commit");
  repo
    .land(&commit, "refs/bugfinder/t/hunter-0")
    .expect("land");
  assert_eq!(
    git(dir, &["rev-parse", "refs/bugfinder/t/hunter-0^"]).trim(),
    head
  );
  assert_eq!(
    git(dir, &["log", "-1", "--format=%an %s", &commit]).trim(),
    "pocket-bugfinder hunter-0: edits"
  );
  assert_eq!(
    git(dir, &["diff", "--name-status", &head, &commit]),
    "M\ta.txt\nD\tgone.txt\nA\tnew.txt\n"
  );
  assert_eq!(git(dir, &["show", &format!("{commit}:a.txt")]), "beta\n");
  let listing = git(dir, &["ls-tree", "-r", &commit]);
  assert!(listing.contains("100755 blob"), "{listing}");
  assert!(listing.contains("120000 blob"), "{listing}");
  // The repository's own checkout is untouched.
  assert_eq!(
    std::fs::read_to_string(dir.join("a.txt")).expect("read"),
    "alpha\n"
  );
  assert_eq!(git(dir, &["status", "--porcelain"]), "");
}
