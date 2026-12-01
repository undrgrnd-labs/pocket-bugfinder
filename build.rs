//! Lists `cc/sysroot/` as `(guest path, bytes)` pairs for `cc::SYSROOT`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
  let mut entries: Vec<_> = fs::read_dir(dir)
    .expect("read sysroot")
    .map(|entry| entry.expect("sysroot entry").path())
    .collect();
  entries.sort();
  for path in entries {
    if path.is_dir() {
      walk(&path, out);
    } else {
      out.push(path);
    }
  }
}

fn main() {
  let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
  let sysroot = root.join("cc/sysroot");
  println!("cargo::rerun-if-changed={}", sysroot.display());
  let mut files = Vec::new();
  walk(&sysroot, &mut files);
  let mut code = String::from("&[\n");
  for path in files {
    let relative = path.strip_prefix(&sysroot).expect("under sysroot");
    let guest = format!("/usr/{}", relative.to_string_lossy().replace('\\', "/"));
    writeln!(
      code,
      "  ({guest:?}, include_bytes!({:?}) as &[u8]),",
      path.display().to_string()
    )
    .expect("write");
  }
  code.push(']');
  let out = PathBuf::from(env::var("OUT_DIR").expect("out dir")).join("sysroot.rs");
  fs::write(out, code).expect("write sysroot.rs");
}
