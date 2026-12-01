//! The terminal view of a hunt: the file tree with every hunter's tag on the
//! line of the file it has open, the hunters, the findings, the board and the
//! hunters' talk, over a timeline that can be paused, scrubbed and sped up.
//!
//! Keys: space pause, ←/→ back or on 30 s (of hunt time), home/end the start
//! or now, +/- speed, n/N next or previous finding, ↑/↓ pick a hunter, enter
//! follow it (its talk in full, its line kept in view), esc stop following,
//! PgUp/PgDn scroll the tree, q quit.

use std::cell::Cell;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
  self, Event as Input, KeyCode, KeyEventKind, KeyModifiers,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use super::{Bubble, Doing, Model, Source};

#[derive(Debug, Clone)]
pub struct Options {
  /// Replay speed, as a multiple of real time.
  pub speed: f64,
  /// For a hunt still running: start from its beginning, not from now.
  pub from_start: bool,
  /// Draw for the Linux console: ASCII marks, 16 colours. See [`console_default`].
  pub console: bool,
}

impl Default for Options {
  fn default() -> Self {
    Self {
      speed: 30.0,
      from_start: false,
      console: console_default(),
    }
  }
}

const SPEEDS: [f64; 10] = [1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 60.0, 120.0, 300.0, 600.0];
/// How long, in real time, a board post shows by its poster's tag.
const BUBBLE_SECS: f64 = 4.0;
/// How long, in real time, a finished hunter stays on its last file.
const LINGER_SECS: f64 = 2.5;

/// Watches the hunt in `dir` until the viewer quits.
pub fn run(dir: &Path, options: Options) -> io::Result<()> {
  let source = Source::open(dir)?;
  CONSOLE.with(|console| console.set(options.console));
  let mut terminal = ratatui::init();
  let blanking = keep_awake();
  let result = App::new(source, options).run(&mut terminal);
  ratatui::restore();
  if let Some(minutes) = blanking {
    let _ = console_codes(&format!("\x1b[9;{minutes}]"));
  }
  result
}

/// On the Linux console, stops the screen blanking (or powering down) while
/// the view is up, and wakes it if it already has, with the console's own
/// codes (`console_codes(4)`: no root needed). Returns the blanking timeout,
/// in minutes, to put back afterwards, if there was one.
fn keep_awake() -> Option<u64> {
  if !console_default() {
    return None;
  }
  let seconds: u64 =
    std::fs::read_to_string("/sys/module/kernel/parameters/consoleblank")
      .ok()
      .and_then(|text| text.trim().parse().ok())
      .unwrap_or(0);
  // Blank after 0 minutes (never), power down after 0 minutes, unblank now.
  console_codes("\x1b[9;0]\x1b[14;0]\x1b[13]").ok()?;
  (seconds > 0).then(|| seconds.div_ceil(60))
}

fn console_codes(codes: &str) -> io::Result<()> {
  use std::io::Write;
  let mut out = io::stdout();
  out.write_all(codes.as_bytes())?;
  out.flush()
}

thread_local! {
  // Drawing for the Linux console (`TERM=linux`, the framebuffer console):
  // its font has box drawing but few other symbols and no emoji, and no
  // underline or italic. With a 512-glyph font (the UTF-8 default) the
  // "bright" bit picks glyphs, so only 8 colours are safe: dark grey would be
  // black, and bright ones show as their dark versions.
  // Per thread: the view draws on one, and tests run side by side.
  static CONSOLE: Cell<bool> = const { Cell::new(false) };
}

fn console() -> bool {
  CONSOLE.with(Cell::get)
}

/// Whether to draw for the Linux console unless told: what `TERM` says.
pub fn console_default() -> bool {
  std::env::var("TERM").is_ok_and(|term| term == "linux")
}

/// `glyph`, or what the console draws instead.
fn g(glyph: &'static str) -> &'static str {
  if !console() {
    return glyph;
  }
  match glyph {
    "● LIVE" => "* LIVE",
    "■ FINISHED: q for the summary" => "# FINISHED: q for the summary",
    "■ END" => "# END",
    "❚❚ PAUSED" => "|| PAUSED",
    "▤ board" => "[board]",
    "⏏ exited" => "[exited]",
    " ◆ bugfinder " => " bugfinder ",
    " · " => " | ",
    "✓" => "+",
    "✗" => "x",
    "★" => "*",
    "·" => ".",
    "··" => "..",
    "●" => "O",
    "▼" => "!",
    "━" => "=",
    "─" => "-",
    "▶" => ">",
    "×" => "x",
    "…" => "~",
    "←→" => "<- ->",
    "±30s" => "30s",
    "↑↓" => "up/dn",
    other => other,
  }
}

fn ellipsis() -> char {
  if console() { '~' } else { '…' }
}

fn rgb(rich: (u8, u8, u8), plain: Color) -> Color {
  if console() {
    plain
  } else {
    Color::Rgb(rich.0, rich.1, rich.2)
  }
}

fn dim() -> Color {
  rgb((98, 104, 116), Color::Gray)
}
fn faint() -> Color {
  rgb((62, 66, 76), Color::Blue)
}
fn ink() -> Color {
  rgb((196, 200, 208), Color::White)
}
fn dir() -> Color {
  rgb((110, 160, 235), Color::LightBlue)
}
fn red() -> Color {
  rgb((240, 84, 84), Color::LightRed)
}
fn green() -> Color {
  rgb((110, 210, 120), Color::LightGreen)
}
fn yellow() -> Color {
  rgb((232, 196, 90), Color::Yellow)
}
fn border() -> Color {
  rgb((70, 76, 90), Color::Blue)
}
fn selected() -> Color {
  rgb((36, 40, 56), Color::Blue)
}
fn bubble_bg() -> Color {
  rgb((40, 40, 48), Color::Reset)
}
fn underline() -> Modifier {
  if console() {
    Modifier::empty()
  } else {
    Modifier::UNDERLINED
  }
}
fn italic() -> Modifier {
  if console() {
    Modifier::empty()
  } else {
    Modifier::ITALIC
  }
}

/// The console's six hues, dark (for backgrounds) and bright.
const HUES: [(Color, Color); 6] = [
  (Color::Red, Color::LightRed),
  (Color::Green, Color::LightGreen),
  (Color::Yellow, Color::LightYellow),
  (Color::Blue, Color::LightBlue),
  (Color::Magenta, Color::LightMagenta),
  (Color::Cyan, Color::LightCyan),
];

/// A hunter's tag: its number on its colour.
fn badge(id: usize) -> Style {
  if console() {
    // The console has only dark backgrounds; dark text on the light ones.
    let hue = HUES[id % HUES.len()].0;
    let ink = match hue {
      Color::Green | Color::Yellow | Color::Cyan => Color::Black,
      _ => Color::White,
    };
    Style::new().fg(ink).bg(hue).add_modifier(Modifier::BOLD)
  } else {
    Style::new()
      .fg(Color::Black)
      .bg(color(id))
      .add_modifier(Modifier::BOLD)
  }
}

/// A hunter's tag colour: spread round the colour wheel by the golden angle.
pub fn color(id: usize) -> Color {
  if console() {
    return HUES[id % HUES.len()].1;
  }
  let hue = (id as f64 * 137.508) % 360.0;
  let (s, l) = (0.62, 0.62);
  let c = (1.0 - (2.0 * l - 1.0f64).abs()) * s;
  let x = c * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
  let m = l - c / 2.0;
  let (r, g, b) = match (hue / 60.0) as u32 {
    0 => (c, x, 0.0),
    1 => (x, c, 0.0),
    2 => (0.0, c, x),
    3 => (0.0, x, c),
    4 => (x, 0.0, c),
    _ => (c, 0.0, x),
  };
  let byte = |v: f64| ((v + m) * 255.0).round() as u8;
  Color::Rgb(byte(r), byte(g), byte(b))
}

fn clock(ms: u64) -> String {
  let secs = ms / 1000;
  if secs >= 3600 {
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
  } else {
    format!("{:02}:{:02}", secs / 60, secs % 60)
  }
}

/// `text` cut to `width` characters, with `…` if it was longer.
fn clip(text: &str, width: usize) -> String {
  if text.chars().count() <= width {
    return text.to_owned();
  }
  if width == 0 {
    return String::new();
  }
  text.chars().take(width - 1).chain([ellipsis()]).collect()
}

/// `text` cut from the left to `width` characters.
fn clip_left(text: &str, width: usize) -> String {
  let count = text.chars().count();
  if count <= width {
    return text.to_owned();
  }
  if width == 0 {
    return String::new();
  }
  [ellipsis()]
    .into_iter()
    .chain(text.chars().skip(count - width + 1))
    .collect()
}

/// `text` word-wrapped to `width` columns.
fn wrap(text: &str, width: usize) -> Vec<String> {
  let width = width.max(8);
  let mut lines = Vec::new();
  let mut line = String::new();
  for word in text.split_whitespace() {
    let mut word = word.to_owned();
    while word.chars().count() > width {
      if !line.is_empty() {
        lines.push(std::mem::take(&mut line));
      }
      let head: String = word.chars().take(width).collect();
      word = word.chars().skip(width).collect();
      lines.push(head);
    }
    let needed =
      line.chars().count() + usize::from(!line.is_empty()) + word.chars().count();
    if needed > width && !line.is_empty() {
      lines.push(std::mem::take(&mut line));
    }
    if !line.is_empty() {
      line.push(' ');
    }
    line.push_str(&word);
  }
  if !line.is_empty() {
    lines.push(line);
  }
  lines
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
  Board,
  Path(String),
  Exited,
}

#[derive(Debug, Clone)]
struct TreeLine {
  key: Key,
  prefix: String,
  name: String,
  dir: bool,
}

/// The tree as `tree` prints it: directories first, then files, by name.
fn tree(model: &Model) -> Vec<TreeLine> {
  let mut children: HashMap<&str, (Vec<&str>, Vec<&str>)> = HashMap::new();
  for (path, stat) in &model.paths {
    if path.is_empty() {
      continue;
    }
    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    let entry = children.entry(parent).or_default();
    if stat.file {
      entry.1.push(path);
    } else {
      entry.0.push(path);
    }
  }
  let mut lines = vec![
    TreeLine {
      key: Key::Board,
      prefix: String::new(),
      name: "board".into(),
      dir: false,
    },
    TreeLine {
      key: Key::Path(String::new()),
      prefix: String::new(),
      name: ".".into(),
      dir: true,
    },
  ];
  fn walk(
    dir: &str,
    indent: &str,
    children: &HashMap<&str, (Vec<&str>, Vec<&str>)>,
    lines: &mut Vec<TreeLine>,
  ) {
    let Some((dirs, files)) = children.get(dir) else {
      return;
    };
    let all: Vec<(&str, bool)> = dirs
      .iter()
      .map(|d| (*d, true))
      .chain(files.iter().map(|f| (*f, false)))
      .collect();
    for (i, (path, is_dir)) in all.iter().enumerate() {
      let last = i + 1 == all.len();
      let name = path.rsplit('/').next().unwrap_or(path);
      lines.push(TreeLine {
        key: Key::Path((*path).to_owned()),
        prefix: format!("{indent}{}", if last { "└── " } else { "├── " }),
        name: name.to_owned(),
        dir: *is_dir,
      });
      if *is_dir {
        let deeper = format!("{indent}{}", if last { "    " } else { "│   " });
        walk(path, &deeper, children, lines);
      }
    }
  }
  walk("", "", &children, &mut lines);
  lines.push(TreeLine {
    key: Key::Exited,
    prefix: String::new(),
    name: "exited".into(),
    dir: false,
  });
  lines
}

struct App {
  source: Source,
  model: Model,
  lines: Vec<TreeLine>,
  index: HashMap<String, usize>,
  /// The moment shown, in hunt milliseconds.
  view: f64,
  playing: bool,
  /// Showing a running hunt as it happens.
  live: bool,
  speed: f64,
  /// The picked hunter, and whether the view follows it.
  selected: Option<usize>,
  follow: bool,
  scroll: usize,
  /// The viewer scrolled the tree; don't move it for them.
  pinned: bool,
  last_scroll: Instant,
  quit: bool,
}

impl App {
  fn new(source: Source, options: Options) -> Self {
    let model = Model::new(&source.meta);
    let live = source.following && !source.finished && !options.from_start;
    let view = if live { source.now_ms() as f64 } else { 0.0 };
    Self {
      source,
      model,
      lines: Vec::new(),
      index: HashMap::new(),
      view,
      playing: true,
      live,
      speed: options.speed,
      selected: None,
      follow: false,
      scroll: 0,
      pinned: false,
      last_scroll: Instant::now(),
      quit: false,
    }
  }

  fn run(mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut last = Instant::now();
    let mut polled = Instant::now();
    while !self.quit {
      if polled.elapsed() >= Duration::from_millis(200) {
        self.source.poll();
        polled = Instant::now();
      }
      let dt = last.elapsed().as_secs_f64();
      last = Instant::now();
      self.tick(dt);
      terminal.draw(|frame| self.draw(frame))?;
      if event::poll(Duration::from_millis(60))? {
        while {
          if let Input::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
          {
            self.key(key.code, key.modifiers);
          }
          event::poll(Duration::ZERO)?
        } {}
      }
    }
    Ok(())
  }

  /// The hunt's latest moment: now, if it's still running.
  fn edge(&self) -> f64 {
    self.source.now_ms() as f64
  }

  /// How fast hunt time is passing on screen, for bubbles and lingering.
  fn rate(&self) -> f64 {
    if self.live { 1.0 } else { self.speed }
  }

  fn tick(&mut self, dt: f64) {
    let edge = self.edge();
    if self.live {
      self.view = edge;
    } else if self.playing {
      self.view += dt * 1000.0 * self.speed;
      if self.view >= edge {
        self.view = edge;
        if self.source.finished {
          self.playing = false;
        } else {
          self.live = true;
        }
      }
    }
    self.seek(self.view);
  }

  fn seek(&mut self, ms: f64) {
    self.view = ms.clamp(0.0, self.edge().max(0.0));
    let ms = self.view as u64;
    if ms < self.model.ms {
      self.model = Model::new(&self.source.meta);
    }
    self.model.advance(&self.source.events, ms);
    if self.model.take_dirty() {
      self.lines = tree(&self.model);
      self.index = self
        .lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| match &line.key {
          Key::Path(path) => Some((path.clone(), i)),
          _ => None,
        })
        .collect();
    }
  }

  fn jump(&mut self, ms: f64) {
    self.live = false;
    self.seek(ms);
  }

  fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
    let ids: Vec<usize> = self.model.hunters.keys().copied().collect();
    let pick = |selected: Option<usize>, step: isize| -> Option<usize> {
      if ids.is_empty() {
        return None;
      }
      let at = selected
        .and_then(|id| ids.iter().position(|other| *other == id))
        .map_or(if step > 0 { -1 } else { 0 }, |at| at as isize);
      Some(ids[(at + step).rem_euclid(ids.len() as isize) as usize])
    };
    match code {
      KeyCode::Char('q') => self.quit = true,
      KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
      KeyCode::Char(' ') => {
        if self.live {
          self.live = false;
          self.playing = false;
        } else {
          self.playing = !self.playing;
          if self.playing && self.view >= self.edge() && self.source.finished {
            self.seek(0.0);
          }
        }
      }
      KeyCode::Left => self.jump(self.view - 30_000.0),
      KeyCode::Right => self.jump(self.view + 30_000.0),
      KeyCode::Home => self.jump(0.0),
      KeyCode::End | KeyCode::Char('l') => {
        self.playing = true;
        if self.source.finished {
          self.jump(self.edge());
        } else {
          self.live = true;
        }
      }
      KeyCode::Char('+') | KeyCode::Char('=') => {
        self.speed = SPEEDS
          .iter()
          .copied()
          .find(|speed| *speed > self.speed)
          .unwrap_or(self.speed);
      }
      KeyCode::Char('-') | KeyCode::Char('_') => {
        self.speed = SPEEDS
          .iter()
          .rev()
          .copied()
          .find(|speed| *speed < self.speed)
          .unwrap_or(self.speed);
      }
      KeyCode::Char('n') | KeyCode::Char('N') => {
        let now = self.view as u64;
        let mut times: Vec<u64> = self
          .source
          .events
          .iter()
          .filter(|event| {
            event.kind == "post" && event.tags.iter().any(|t| t == "finding")
          })
          .map(|event| event.ms)
          .collect();
        times.sort_unstable();
        let target = if code == KeyCode::Char('n') {
          times.into_iter().find(|ms| *ms > now + 500)
        } else {
          times.into_iter().rev().find(|ms| *ms + 3000 < now)
        };
        if let Some(ms) = target {
          // Just before, to see it filed.
          self.jump(ms.saturating_sub(1500) as f64);
          self.playing = true;
        }
      }
      KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
        self.selected = pick(self.selected, 1);
      }
      KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
        self.selected = pick(self.selected, -1);
      }
      KeyCode::Enter | KeyCode::Char('f') => {
        if self.selected.is_none() {
          self.selected = pick(None, 1);
        }
        self.follow = !self.follow;
        self.pinned = false;
      }
      KeyCode::Esc => {
        if self.follow || self.selected.is_some() {
          self.follow = false;
          self.selected = None;
        } else {
          self.quit = true;
        }
      }
      KeyCode::PageDown => {
        self.scroll += 10;
        self.pinned = true;
      }
      KeyCode::PageUp => {
        self.scroll = self.scroll.saturating_sub(10);
        self.pinned = true;
      }
      KeyCode::Char('a') => self.pinned = false,
      _ => {}
    }
  }

  /// The tree line a hunter's tag is on.
  fn line_of(&self, id: usize) -> usize {
    let Some(hunter) = self.model.hunters.get(&id) else {
      return 1;
    };
    if let Some((ended, _)) = &hunter.ended
      && self.model.ms.saturating_sub(*ended) as f64 > LINGER_SECS * 1000.0 * self.rate()
    {
      return self.lines.len().saturating_sub(1);
    }
    if hunter.doing == Doing::Board {
      return 0;
    }
    let mut path = hunter.at.as_str();
    loop {
      if let Some(line) = self.index.get(path) {
        return *line;
      }
      match path.rsplit_once('/') {
        Some((parent, _)) => path = parent,
        None => return self.index.get("").copied().unwrap_or(1),
      }
    }
  }

  fn draw(&mut self, frame: &mut Frame<'_>) {
    let area = frame.area();
    let feed_height = if self.follow { area.height / 3 } else { 9 }.max(5);
    let [header, body, feed, footer] = Layout::vertical([
      Constraint::Length(3),
      Constraint::Min(6),
      Constraint::Length(feed_height),
      Constraint::Length(2),
    ])
    .areas(area);
    self.draw_header(frame, header);
    if body.width >= 100 {
      let [left, right] =
        Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
          .areas(body);
      self.draw_tree(frame, left);
      let hunters = (self.model.hunters.len() as u16 + 2)
        .min(right.height * 2 / 5)
        .max(3);
      let findings = (self.model.findings.len() as u16 + 2).clamp(3, 8);
      let [top, middle, bottom] = Layout::vertical([
        Constraint::Length(hunters),
        Constraint::Length(findings),
        Constraint::Min(3),
      ])
      .areas(right);
      self.draw_hunters(frame, top);
      self.draw_findings(frame, middle);
      self.draw_board(frame, bottom);
    } else {
      let [top, bottom] =
        Layout::vertical([Constraint::Percentage(62), Constraint::Percentage(38)])
          .areas(body);
      self.draw_tree(frame, top);
      self.draw_board(frame, bottom);
    }
    self.draw_feed(frame, feed);
    self.draw_footer(frame, footer);
  }

  fn panel(title: impl Into<String>, extra: Option<Span<'static>>) -> Block<'static> {
    let mut spans = vec![Span::styled(
      format!(" {} ", title.into()),
      Style::new().fg(ink()).add_modifier(Modifier::BOLD),
    )];
    if let Some(extra) = extra {
      spans.push(extra);
      spans.push(Span::raw(" "));
    }
    Block::bordered()
      .border_type(if console() {
        BorderType::Plain
      } else {
        BorderType::Rounded
      })
      .border_style(Style::new().fg(border()))
      .title(Line::from(spans))
  }

  fn draw_header(&self, frame: &mut Frame<'_>, area: Rect) {
    let meta = &self.source.meta;
    let run = self
      .source
      .dir
      .file_name()
      .map_or(String::new(), |name| name.to_string_lossy().into_owned());
    let (state, state_style) = if self.live {
      (
        g("● LIVE").to_owned(),
        Style::new().fg(red()).add_modifier(Modifier::BOLD),
      )
    } else if self.source.finished && self.view >= self.edge() && !self.playing {
      (
        if self.source.following {
          g("■ FINISHED: q for the summary")
        } else {
          g("■ END")
        }
        .to_owned(),
        Style::new().fg(green()).add_modifier(Modifier::BOLD),
      )
    } else if self.playing {
      (
        format!("{} REPLAY {}{}", g("▶"), self.speed, g("×")),
        Style::new().fg(yellow()).add_modifier(Modifier::BOLD),
      )
    } else {
      (
        g("❚❚ PAUSED").to_owned(),
        Style::new().fg(yellow()).add_modifier(Modifier::BOLD),
      )
    };
    let mut about = vec![format!(
      "{} hunters",
      self.model.hunters.len().max(meta.agents)
    )];
    if !meta.mode.is_empty() {
      about.push(meta.mode.clone());
    }
    if !meta.model.is_empty() {
      about.push(meta.model.clone());
    }
    let left = vec![
      Span::styled(
        g(" ◆ bugfinder "),
        Style::new()
          .fg(Color::Black)
          .bg(ink())
          .add_modifier(Modifier::BOLD),
      ),
      Span::styled(
        format!(" {run} "),
        Style::new().fg(ink()).add_modifier(Modifier::BOLD),
      ),
      Span::styled(about.join(g(" · ")), Style::new().fg(dim())),
    ];
    let used: usize = left.iter().map(Span::width).sum();
    let pad = (area.width as usize).saturating_sub(used + state.chars().count() + 1);
    let mut first = left;
    first.push(Span::raw(" ".repeat(pad)));
    first.push(Span::styled(state, state_style));

    let prompt = meta
      .prompt
      .lines()
      .map(str::trim)
      .find(|line| !line.is_empty())
      .unwrap_or("");
    let second = Line::from(Span::styled(
      format!(" {}", clip(prompt, area.width.saturating_sub(2) as usize)),
      Style::new().fg(dim()).add_modifier(italic()),
    ));

    let m = &self.model;
    let hunting = m.hunters.values().filter(|h| h.ended.is_none()).count();
    let confirms: usize = m
      .findings
      .values()
      .map(|f| f.reviews.iter().filter(|(_, v)| v == "confirm").count())
      .sum();
    let stat = |label: &str, value: String, color: Color| {
      vec![
        Span::styled(format!(" {label} "), Style::new().fg(dim())),
        Span::styled(value, Style::new().fg(color).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
      ]
    };
    let mut third = Vec::new();
    third.extend(stat(
      "hunting",
      format!("{hunting}/{}", m.hunters.len()),
      ink(),
    ));
    third.extend(stat("tool calls", m.calls.to_string(), ink()));
    third.extend(stat("reads", m.reads.to_string(), ink()));
    third.extend(stat("greps", m.greps.to_string(), ink()));
    third.extend(stat("posts", m.posts.len().to_string(), ink()));
    third.extend(stat(
      "findings",
      m.findings.len().to_string(),
      if m.findings.is_empty() { ink() } else { red() },
    ));
    third.extend(stat("confirmations", confirms.to_string(), green()));
    if let Some(id) = self.selected {
      third.push(Span::styled(
        if self.follow {
          " following "
        } else {
          " picked "
        },
        Style::new().fg(dim()),
      ));
      third.push(Span::styled(format!("{id:02}"), badge(id)));
    }
    frame.render_widget(
      Paragraph::new(vec![Line::from(first), second, Line::from(third)]),
      area,
    );
  }

  fn draw_tree(&mut self, frame: &mut Frame<'_>, area: Rect) {
    let block = Self::panel(
      "tree",
      Some(Span::styled(
        format!("{} paths", self.model.paths.len().saturating_sub(1)),
        Style::new().fg(dim()),
      )),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = inner.height as usize;
    let width = inner.width as usize;

    // Who's on which line.
    let mut on: HashMap<usize, Vec<usize>> = HashMap::new();
    for id in self.model.hunters.keys() {
      on.entry(self.line_of(*id)).or_default().push(*id);
    }

    // Keep the followed hunter in the middle; otherwise the latest mover in
    // view, without jumping about more than every second or so.
    let rows = self.lines.len();
    let target = if self.follow {
      self.selected.map(|id| self.line_of(id))
    } else {
      self
        .model
        .hunters
        .values()
        .filter(|h| h.ended.is_none())
        .max_by_key(|h| h.last_ms)
        .map(|h| self.line_of(h.id))
    };
    if let Some(target) = target.filter(|_| !self.pinned) {
      if self.follow {
        self.scroll = target.saturating_sub(height / 2);
      } else if (target < self.scroll + 2 || target + 2 >= self.scroll + height)
        && self.last_scroll.elapsed() > Duration::from_millis(1200)
      {
        self.scroll = target.saturating_sub(height / 3);
        self.last_scroll = Instant::now();
      }
    }
    self.scroll = self.scroll.min(rows.saturating_sub(height));

    let followed_line = self.selected.map(|id| self.line_of(id));
    let mut out = Vec::new();
    for (i, line) in self.lines.iter().enumerate().skip(self.scroll).take(height) {
      let mut spans = Vec::new();
      spans.push(Span::styled(line.prefix.clone(), Style::new().fg(faint())));
      match &line.key {
        Key::Board => {
          spans.push(Span::styled(
            g("▤ board"),
            Style::new().fg(yellow()).add_modifier(Modifier::BOLD),
          ));
          spans.push(Span::styled(
            format!(" ({} posts)", self.model.posts.len()),
            Style::new().fg(dim()),
          ));
        }
        Key::Exited => {
          let gone = on.get(&i).map_or(0, Vec::len);
          spans.push(Span::styled(
            g("⏏ exited"),
            Style::new().fg(dim()).add_modifier(Modifier::BOLD),
          ));
          spans.push(Span::styled(format!(" ({gone})"), Style::new().fg(dim())));
        }
        Key::Path(path) => {
          let findings: Vec<_> = self
            .model
            .findings
            .values()
            .filter(|f| &f.path == path)
            .collect();
          let stat = self.model.paths.get(path).cloned().unwrap_or_default();
          let style = if !findings.is_empty() {
            Style::new().fg(red()).add_modifier(Modifier::BOLD)
          } else if line.dir {
            Style::new().fg(dir()).add_modifier(Modifier::BOLD)
          } else {
            // Brighter the more it's been read.
            let heat = (stat.reads.min(10) as f64 / 10.0).sqrt();
            let level = (120.0 + heat * 135.0) as u8;
            Style::new().fg(if console() {
              if stat.reads >= 3 {
                Color::White
              } else {
                Color::Gray
              }
            } else {
              Color::Rgb(level, level, level.saturating_add(6))
            })
          };
          let name = if line.dir && !path.is_empty() {
            format!("{}/", line.name)
          } else {
            line.name.clone()
          };
          spans.push(Span::styled(name, style));
          if !line.dir && stat.reads > 0 {
            spans.push(Span::styled(
              format!(" {}", stat.reads),
              Style::new().fg(faint()),
            ));
          }
          for finding in findings {
            spans.push(Span::styled(
              format!("  #{}", finding.id),
              Style::new().fg(red()).add_modifier(Modifier::BOLD),
            ));
            if !finding.reviews.is_empty() {
              spans.push(Span::raw(" "));
            }
            for (_, verdict) in &finding.reviews {
              let (glyph, color) = match verdict.as_str() {
                "confirm" => (g("✓"), green()),
                "refute" => (g("✗"), red()),
                _ => ("?", yellow()),
              };
              spans.push(Span::styled(
                glyph,
                Style::new().fg(color).add_modifier(Modifier::BOLD),
              ));
            }
          }
        }
      }
      // The tags, as many as fit.
      let mut ids = on.get(&i).cloned().unwrap_or_default();
      if line.key == Key::Exited {
        ids.clear();
      }
      if !ids.is_empty() {
        let used: usize = spans.iter().map(Span::width).sum();
        let mut room = width.saturating_sub(used + 2);
        spans.push(Span::raw(" "));
        let total = ids.len();
        for (n, id) in ids.iter().enumerate() {
          let hunter = &self.model.hunters[id];
          let bubble = hunter.bubble.filter(|(_, at)| {
            (self.model.ms.saturating_sub(*at) as f64)
              < BUBBLE_SECS * 1000.0 * self.rate()
          });
          let need = 3 + usize::from(bubble.is_some());
          let left = total - n;
          if need > room || (left > 1 && need + 4 > room) {
            spans.push(Span::styled(format!(" +{left}"), Style::new().fg(dim())));
            break;
          }
          room -= need;
          spans.push(Span::raw(" "));
          let picked = self.selected == Some(*id);
          let dimmed = self.follow && !picked;
          let c = color(*id);
          let outlined = matches!(
            hunter.doing,
            Doing::Grepping | Doing::Listing | Doing::Board
          );
          let mut style = if dimmed {
            Style::new().fg(dim()).bg(faint())
          } else if hunter.ended.is_some() {
            Style::new().fg(c).add_modifier(Modifier::DIM)
          } else if outlined {
            Style::new()
              .fg(c)
              .add_modifier(Modifier::BOLD | underline())
          } else {
            badge(hunter.id)
          };
          if picked {
            style = style.add_modifier(Modifier::REVERSED);
          }
          spans.push(Span::styled(format!("{id:02}"), style));
          if let Some((bubble, _)) = bubble {
            let color = match bubble {
              Bubble::Finding | Bubble::Refute => red(),
              Bubble::Confirm => green(),
              Bubble::Unsure | Bubble::Verified => yellow(),
              Bubble::Note => ink(),
            };
            spans.push(Span::styled(
              g(bubble.glyph()),
              Style::new()
                .fg(color)
                .bg(bubble_bg())
                .add_modifier(Modifier::BOLD),
            ));
          }
        }
      }
      let mut row = Line::from(spans);
      if followed_line == Some(i) && self.follow {
        row = row.style(Style::new().bg(selected()));
      }
      out.push(row);
    }
    frame.render_widget(Paragraph::new(out), inner);
  }

  fn draw_hunters(&self, frame: &mut Frame<'_>, area: Rect) {
    let hunting = self
      .model
      .hunters
      .values()
      .filter(|h| h.ended.is_none())
      .count();
    let block = Self::panel(
      "hunters",
      Some(Span::styled(
        format!("{hunting} hunting"),
        Style::new().fg(dim()),
      )),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = inner.height as usize;
    let width = inner.width as usize;
    let hunters: Vec<_> = self.model.hunters.values().collect();
    let at = self
      .selected
      .and_then(|id| hunters.iter().position(|h| h.id == id))
      .unwrap_or(0);
    let skip = at
      .saturating_sub(height.saturating_sub(1))
      .min(hunters.len().saturating_sub(height));
    let mut out = Vec::new();
    for hunter in hunters.iter().skip(skip).take(height) {
      let c = color(hunter.id);
      let failed = hunter
        .ended
        .as_ref()
        .is_some_and(|(_, why)| !why.is_empty());
      let (doing, doing_color) = if failed {
        ("FAIL", red())
      } else {
        (
          hunter.doing.label(),
          match hunter.doing {
            Doing::Done => dim(),
            Doing::Reading => ink(),
            Doing::Posting => yellow(),
            Doing::Board => yellow(),
            _ => dim(),
          },
        )
      };
      let place = if hunter.at.is_empty() {
        ".".to_owned()
      } else {
        hunter.at.clone()
      };
      let place = clip_left(&place, 22);
      let mut spans = vec![
        Span::styled(
          format!("{:02}", hunter.id),
          if hunter.ended.is_some() {
            Style::new().fg(c)
          } else {
            badge(hunter.id)
          },
        ),
        Span::styled(format!(" {doing:<5}"), Style::new().fg(doing_color)),
        Span::styled(format!(" t{:<3}", hunter.turn), Style::new().fg(dim())),
        Span::styled(format!(" {place:<22} "), Style::new().fg(ink())),
      ];
      let used: usize = spans.iter().map(Span::width).sum();
      let said = if failed {
        hunter
          .ended
          .as_ref()
          .map(|(_, why)| why.clone())
          .unwrap_or_default()
      } else {
        hunter.said.clone()
      };
      spans.push(Span::styled(
        clip(&said, width.saturating_sub(used)),
        Style::new().fg(if failed { red() } else { dim() }),
      ));
      let mut line = Line::from(spans);
      if self.selected == Some(hunter.id) {
        line = line.style(Style::new().bg(selected()));
      }
      out.push(line);
    }
    frame.render_widget(Paragraph::new(out), inner);
  }

  fn draw_findings(&self, frame: &mut Frame<'_>, area: Rect) {
    let block = Self::panel(
      "findings",
      Some(Span::styled(
        self.model.findings.len().to_string(),
        Style::new().fg(if self.model.findings.is_empty() {
          dim()
        } else {
          red()
        }),
      )),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = inner.width as usize;
    let mut out = Vec::new();
    if self.model.findings.is_empty() {
      out.push(Line::from(Span::styled(
        "none filed yet",
        Style::new().fg(faint()),
      )));
    }
    // The best confirmed first.
    let mut findings: Vec<_> = self.model.findings.values().collect();
    findings.sort_by_key(|f| {
      let score = |v: &str| f.reviews.iter().filter(|(_, r)| r == v).count() as isize;
      (-(score("confirm") - score("refute")), f.id)
    });
    for finding in findings.into_iter().take(inner.height as usize) {
      let mut spans = vec![
        Span::styled(
          format!("#{:<3}", finding.id),
          Style::new().fg(red()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
          format!("{:<6} ", finding.confidence),
          Style::new().fg(match finding.confidence.as_str() {
            "high" => red(),
            "medium" => yellow(),
            _ => dim(),
          }),
        ),
      ];
      let mut marks = String::new();
      for (_, verdict) in &finding.reviews {
        marks.push(match verdict.as_str() {
          "confirm" if console() => '+',
          "refute" if console() => 'x',
          "confirm" => '✓',
          "refute" => '✗',
          _ => '?',
        });
      }
      let confirmed = finding
        .reviews
        .iter()
        .filter(|(_, v)| v == "confirm")
        .count();
      let refuted = finding
        .reviews
        .iter()
        .filter(|(_, v)| v == "refute")
        .count();
      spans.push(Span::styled(
        format!("{:<5} ", clip(&marks, 5)),
        Style::new().fg(if confirmed > refuted {
          green()
        } else if refuted > 0 {
          red()
        } else {
          yellow()
        }),
      ));
      let file = finding
        .location
        .rsplit('/')
        .next()
        .unwrap_or(&finding.location);
      spans.push(Span::styled(
        format!("{} ", clip(file, 24)),
        Style::new().fg(ink()),
      ));
      let used: usize = spans.iter().map(Span::width).sum();
      spans.push(Span::styled(
        clip(&finding.title, width.saturating_sub(used)),
        Style::new().fg(dim()),
      ));
      out.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(out), inner);
  }

  fn draw_board(&self, frame: &mut Frame<'_>, area: Rect) {
    let block = Self::panel(
      "board",
      Some(Span::styled(
        format!("{} posts", self.model.posts.len()),
        Style::new().fg(dim()),
      )),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = inner.width as usize;
    let posts = &self.model.posts;
    let shown: Vec<_> = posts
      .iter()
      .filter(|post| !self.follow || post.hunter == self.selected)
      .collect();
    let skip = shown.len().saturating_sub(inner.height as usize);
    let mut out = Vec::new();
    for post in shown.into_iter().skip(skip) {
      let has = |tag: &str| post.tags.iter().any(|t| t == tag);
      let (glyph, glyph_color, text) = if has("finding") {
        let title = self
          .model
          .findings
          .get(&post.id)
          .map_or_else(|| post.text.clone(), |finding| finding.title.clone());
        ("!", red(), title)
      } else if has("review") {
        let (glyph, color) = if has("confirm") {
          (g("✓"), green())
        } else if has("refute") {
          (g("✗"), red())
        } else {
          ("?", yellow())
        };
        let text = post
          .text
          .strip_prefix("REVIEW of ")
          .unwrap_or(&post.text)
          .to_owned();
        (glyph, color, text)
      } else if has("verified") {
        (g("★"), yellow(), post.text.clone())
      } else {
        (g("·"), dim(), post.text.clone())
      };
      let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
      let mut spans = vec![Span::styled(
        format!("#{:<3} ", post.id),
        Style::new().fg(dim()),
      )];
      if let Some(id) = post.hunter {
        spans.push(Span::styled(
          format!("{id:02}"),
          Style::new().fg(color(id)).add_modifier(Modifier::BOLD),
        ));
      } else {
        spans.push(Span::raw("  "));
      }
      spans.push(Span::styled(
        format!(" {glyph} "),
        Style::new().fg(glyph_color).add_modifier(Modifier::BOLD),
      ));
      let used: usize = spans.iter().map(Span::width).sum();
      spans.push(Span::styled(
        clip(&text, width.saturating_sub(used)),
        Style::new().fg(if has("finding") { ink() } else { dim() }),
      ));
      out.push(Line::from(spans));
    }
    if out.is_empty() {
      out.push(Line::from(Span::styled(
        "nothing posted yet",
        Style::new().fg(faint()),
      )));
    }
    frame.render_widget(Paragraph::new(out), inner);
  }

  fn draw_feed(&self, frame: &mut Frame<'_>, area: Rect) {
    let title = match (self.follow, self.selected) {
      (true, Some(id)) => format!("hunter {id:02}"),
      _ => "talk".to_owned(),
    };
    let block = Self::panel(title, None);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = inner.width as usize;
    let height = inner.height as usize;
    // Following one hunter, its words in full; else everyone's, a line each.
    let gutter = 10;
    let mut out: Vec<Line<'_>> = Vec::new();
    for said in self.model.said.iter().rev() {
      if self.follow && said.hunter != self.selected {
        continue;
      }
      let style = if said.headline {
        Style::new()
          .fg(said.hunter.map_or(ink(), color))
          .add_modifier(Modifier::BOLD)
      } else {
        Style::new().fg(ink())
      };
      let text = if said.headline {
        format!("{} {}", g("▶"), said.text)
      } else {
        said.text.clone()
      };
      let body = if self.follow {
        wrap(&text, width.saturating_sub(gutter))
      } else {
        vec![clip(&text, width.saturating_sub(gutter))]
      };
      let mut lines = Vec::new();
      for (n, part) in body.into_iter().enumerate() {
        let mut spans = Vec::new();
        if n == 0 {
          spans.push(Span::styled(
            format!("{:>5} ", clock(said.ms)),
            Style::new().fg(faint()),
          ));
          match said.hunter {
            Some(id) => spans.push(Span::styled(format!("{id:02}"), badge(id))),
            None => spans.push(Span::styled(g("··"), Style::new().fg(dim()))),
          }
          spans.push(Span::raw("  "));
        } else {
          spans.push(Span::raw(" ".repeat(gutter)));
        }
        spans.push(Span::styled(part, style));
        lines.push(Line::from(spans));
      }
      for line in lines.into_iter().rev() {
        out.push(line);
      }
      if out.len() >= height {
        break;
      }
    }
    out.truncate(height);
    out.reverse();
    frame.render_widget(Paragraph::new(out), inner);
  }

  fn draw_footer(&self, frame: &mut Frame<'_>, area: Rect) {
    let edge = self.edge().max(1.0);
    let now = clock(self.view as u64);
    let end = clock(edge as u64);
    let bar = (area.width as usize)
      .saturating_sub(now.len() + end.len() + 4)
      .max(10);
    let cursor = ((self.view / edge) * (bar - 1) as f64).round() as usize;
    let mut marks = vec![None; bar];
    for event in &self.source.events {
      if event.kind == "post" && event.tags.iter().any(|t| t == "finding") {
        let at = ((event.ms as f64 / edge) * (bar - 1) as f64).round() as usize;
        marks[at.min(bar - 1)] = Some(());
      }
    }
    let mut spans = vec![Span::styled(
      format!(" {now} "),
      Style::new().fg(ink()).add_modifier(Modifier::BOLD),
    )];
    for (i, mark) in marks.iter().enumerate() {
      let (glyph, style) = if i == cursor {
        (
          g("●"),
          Style::new().fg(if self.live { red() } else { yellow() }),
        )
      } else if mark.is_some() {
        (g("▼"), Style::new().fg(red()))
      } else if i < cursor {
        (g("━"), Style::new().fg(dim()))
      } else {
        (g("─"), Style::new().fg(faint()))
      };
      spans.push(Span::styled(glyph, style));
    }
    spans.push(Span::styled(format!(" {end}"), Style::new().fg(dim())));
    let keys = [
      ("space", "pause"),
      (g("←→"), g("±30s")),
      ("+-", "speed"),
      ("n", "next finding"),
      (g("↑↓"), "pick"),
      ("enter", "follow"),
      ("end", if self.source.finished { "end" } else { "live" }),
      ("q", "quit"),
    ];
    let mut help = vec![Span::raw(" ")];
    for (key, what) in keys {
      help.push(Span::styled(
        key,
        Style::new().fg(ink()).add_modifier(Modifier::BOLD),
      ));
      help.push(Span::styled(format!(" {what}   "), Style::new().fg(dim())));
    }
    frame.render_widget(
      Paragraph::new(vec![Line::from(spans), Line::from(help)]),
      area,
    );
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::watch::{Event, Meta};

  #[test]
  fn the_tree_puts_directories_first_and_board_and_exited_around_it() {
    let mut model = Model::new(&Meta::default());
    let read = |path: &str| Event {
      ms: 1,
      kind: "tool".into(),
      hunter: Some(0),
      tool: Some("read_file".into()),
      path: Some(path.into()),
      ..Event::default()
    };
    model.advance(
      &[read("fs/ext4/xattr.c"), read("fs/a.c"), read("block/bio.c")],
      5,
    );
    let lines: Vec<String> = tree(&model)
      .into_iter()
      .map(|line| format!("{}{}", line.prefix, line.name))
      .collect();
    assert_eq!(
      lines,
      [
        "board",
        ".",
        "├── block",
        "│   └── bio.c",
        "└── fs",
        "    ├── ext4",
        "    │   └── xattr.c",
        "    └── a.c",
        "exited",
      ]
    );
  }

  /// The Linux console's font has ASCII and box drawing; nothing else is safe.
  #[test]
  fn the_console_view_draws_only_what_the_console_font_has() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    CONSOLE.with(|console| console.set(true));
    let dir = tempfile::tempdir().expect("tempdir");
    let events = [
      r##"{"ms":0,"kind":"start","unix_ms":1}"##,
      r##"{"ms":5,"kind":"tool","hunter":0,"turn":1,"tool":"read_file","path":"fs/ext4/xattr.c"}"##,
      r##"{"ms":6,"kind":"tool","hunter":1,"turn":1,"tool":"grep","path":"fs"}"##,
      r##"{"ms":7,"kind":"checkpoint","hunter":1,"turn":1,"text":"IDEA: refcount leak"}"##,
      r##"{"ms":8,"kind":"post","hunter":0,"id":1,"tags":["finding","high"],"text":"FINDING: leak\nLocation: fs/ext4/xattr.c:9"}"##,
      r##"{"ms":9,"kind":"post","hunter":1,"id":2,"tags":["review","#1","confirm"],"text":"REVIEW of #1 (confirm): yes"}"##,
      r##"{"ms":10,"kind":"post","hunter":1,"id":3,"tags":["verified"],"text":"done"}"##,
      r##"{"ms":11,"kind":"end","hunter":0,"text":"3 turns"}"##,
    ];
    std::fs::write(dir.path().join("events.jsonl"), events.join("\n") + "\n")
      .expect("write");
    std::fs::write(dir.path().join("results.json"), "[]").expect("write");
    let source = Source::open(dir.path()).expect("open");
    let mut app = App::new(source, Options::default());
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).expect("terminal");
    for (playing, at) in [(false, 9.0), (true, 9.0), (false, 1e9)] {
      app.playing = playing;
      app.jump(at);
      terminal.draw(|frame| app.draw(frame)).expect("draw");
      let buffer = terminal.backend().buffer();
      for cell in &buffer.content {
        let symbol = cell.symbol();
        assert!(
          symbol
            .chars()
            .all(|c| c.is_ascii() || "─│├└┌┐┘".contains(c)),
          "{symbol:?} isn't in the console font"
        );
        for color in [cell.fg, cell.bg] {
          assert!(
            // Dark grey is black on a 512-glyph console font.
            !matches!(color, Color::Rgb(..) | Color::Indexed(_) | Color::DarkGray),
            "{color:?}"
          );
        }
        assert!(
          !cell
            .modifier
            .intersects(Modifier::UNDERLINED | Modifier::ITALIC)
        );
      }
    }
    CONSOLE.with(|console| console.set(false));
  }

  #[test]
  fn wrapping_and_clipping() {
    assert_eq!(wrap("one two three four", 9), ["one two", "three", "four"]);
    assert_eq!(clip("abcdef", 4), "abc…");
    assert_eq!(clip_left("fs/ext4/xattr.c", 8), "…xattr.c");
  }
}
