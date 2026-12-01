//! A message board every hunter in a hunt shares: a hunter posts what it
//! learned (a reproduction, a dead end, a suspect line) and the others read
//! or search it. It lives on the host, so posts reach the other machines at
//! once; [`crate::host::HuntHost`] serves it to each machine as tools, and
//! signs its posts.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use serde::Serialize;

/// Longest post kept, in characters.
const MAX_POST: usize = 4000;

#[derive(Debug, Clone, Serialize)]
pub struct Post {
  /// 1, 2, 3...: a reader passes the last id it saw as `after`.
  pub id: usize,
  pub author: String,
  /// Milliseconds since the hunt began.
  pub at_ms: u64,
  pub tags: Vec<String>,
  pub text: String,
}

#[derive(Debug, Clone)]
pub struct Board {
  posts: Arc<Mutex<Vec<Post>>>,
  began: Instant,
}

impl Default for Board {
  fn default() -> Self {
    Self {
      posts: Arc::default(),
      began: Instant::now(),
    }
  }
}

impl Board {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn posts(&self) -> Vec<Post> {
    self.lock().clone()
  }

  pub fn post(&self, author: &str, text: &str, tags: Vec<String>) -> usize {
    let mut posts = self.lock();
    let id = posts.len() + 1;
    posts.push(Post {
      id,
      author: author.to_owned(),
      at_ms: self.began.elapsed().as_millis() as u64,
      tags,
      text: text.chars().take(MAX_POST).collect(),
    });
    id
  }

  /// Posts after `after`, oldest first, at most `limit` of the newest, and
  /// how many older ones that left out.
  pub fn read(
    &self,
    after: usize,
    limit: usize,
    exclude: Option<&str>,
  ) -> (Vec<Post>, usize) {
    let posts = self.lock();
    let fresh: Vec<&Post> = posts
      .iter()
      .filter(|post| post.id > after && Some(post.author.as_str()) != exclude)
      .collect();
    let skip = fresh.len().saturating_sub(limit);
    (fresh.into_iter().skip(skip).cloned().collect(), skip)
  }

  pub fn get(&self, id: usize) -> Option<Post> {
    self.lock().get(id.wrapping_sub(1)).cloned()
  }

  /// Posts whose text or tags contain every word of `query` (any case), and
  /// whose author is `author` if given; newest first.
  pub fn search(&self, query: &str, author: Option<&str>, limit: usize) -> Vec<Post> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    self
      .lock()
      .iter()
      .rev()
      .filter(|post| author.is_none_or(|author| post.author == author))
      .filter(|post| {
        let haystack = format!("{} {}", post.text, post.tags.join(" ")).to_lowercase();
        words.iter().all(|word| haystack.contains(word.as_str()))
      })
      .take(limit)
      .cloned()
      .collect()
  }

  /// The board as Markdown, for the run directory.
  pub fn markdown(&self) -> String {
    let mut out = String::from("# Board\n");
    for post in self.lock().iter() {
      let tags = if post.tags.is_empty() {
        String::new()
      } else {
        format!(" [{}]", post.tags.join(", "))
      };
      out.push_str(&format!(
        "\n## #{} {} at {:.1}s{tags}\n\n{}\n",
        post.id,
        post.author,
        post.at_ms as f64 / 1000.0,
        post.text
      ));
    }
    out
  }

  /// How many posts there are: the id of the newest.
  pub fn len(&self) -> usize {
    self.lock().len()
  }

  pub fn is_empty(&self) -> bool {
    self.lock().is_empty()
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Post>> {
    self.posts.lock().unwrap_or_else(PoisonError::into_inner)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn texts(posts: &[Post]) -> Vec<&str> {
    posts.iter().map(|post| post.text.as_str()).collect()
  }

  #[test]
  fn hunters_read_each_other_and_search_by_word_and_tag() {
    let board = Board::new();
    board.post("hunter-0", "Segfault in parse_line", vec!["repro".into()]);
    board.post(
      "hunter-1",
      "parse_line is fine; look at the tokenizer",
      vec![],
    );
    board.post(
      "hunter-0",
      "tokenizer drops the last byte",
      vec!["src/tok.c".into()],
    );

    assert_eq!(texts(&board.read(1, 20, None).0).len(), 2);
    assert_eq!(
      texts(&board.read(0, 20, Some("hunter-0")).0),
      ["parse_line is fine; look at the tokenizer"]
    );
    // limit keeps the newest.
    assert_eq!(
      texts(&board.read(0, 1, None).0),
      ["tokenizer drops the last byte"]
    );
    // Every word must match, in text or tags, any case; newest first.
    assert_eq!(
      texts(&board.search("PARSE_LINE", None, 20)),
      [
        "parse_line is fine; look at the tokenizer",
        "Segfault in parse_line"
      ]
    );
    assert_eq!(
      texts(&board.search("tok.c last", None, 20)),
      ["tokenizer drops the last byte"]
    );
    assert_eq!(texts(&board.search("repro", Some("hunter-1"), 20)).len(), 0);
    assert_eq!(board.read(0, 1, None).1, 2);
    assert_eq!(
      board.get(2).map(|post| post.author),
      Some("hunter-1".to_owned())
    );
    assert!(board.get(0).is_none() && board.get(4).is_none());
  }
}
