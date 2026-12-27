use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use lofty::file::TaggedFileExt;
use lofty::tag::Accessor;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, List, ListState, Paragraph, Tabs, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::art::{self, Cover};

const STEEL: Color = Color::Rgb(0xC9, 0xD1, 0xD9);
const STRAW: Color = Color::Rgb(0xD6, 0xB2, 0x5E);
const ASH: Color = Color::Rgb(0x5C, 0x63, 0x70);

const PLAYLIST: usize = 0;
const STARRED: usize = 1;
const FIND: usize = 2;

// Limits keep huge folders from freezing the app
const MAX_ENTRIES: usize = 5_000;
const MAX_RESULTS: usize = 500;
const MAX_VISITS: usize = 20_000;
const MAX_DEPTH: usize = 6;
const MAX_IMAGE: u64 = 20 * 1024 * 1024;

const AUDIO: [&str; 5] = ["mp3", "flac", "wav", "ogg", "m4a"];
const VIDEO: [&str; 3] = ["mp4", "mkv", "webm"];

struct Entry {
    path: PathBuf,
    // Built once so drawing doesn't touch the disk
    label: String,
}

impl Entry {
    fn new(path: PathBuf) -> Self {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let mark = if path.is_dir() {
            "▸ "
        } else if is_media(&path) {
            "♪ "
        } else {
            "  "
        };
        // File names are untrusted text, so control codes are stripped
        let label = format!("{mark}{}", crate::clean(&name.to_string_lossy()));
        Self { path, label }
    }
}

#[derive(Default)]
struct Preview {
    lines: Vec<String>,
    cover: Option<Cover>,
}

enum Outcome {
    Quit,
    Play(Vec<PathBuf>, usize),
}

pub struct Browser {
    tab: usize,
    dir: PathBuf,
    files: Vec<Entry>,
    // Search results replace the folder listing while present
    results: Option<Vec<Entry>>,
    playlist: Vec<Entry>,
    stars: Vec<Entry>,
    lists: [ListState; 3],
    query: String,
    typing: bool,
    preview: Preview,
    previewed: Option<PathBuf>,
    pub status: String,
}

fn home() -> PathBuf {
    env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

pub fn config_dir() -> PathBuf {
    home().join(".config/bankai")
}

fn extension(path: &Path) -> String {
    let extension = path.extension().and_then(OsStr::to_str);
    extension.unwrap_or_default().to_ascii_lowercase()
}

fn is_media(path: &Path) -> bool {
    let extension = extension(path);
    AUDIO.contains(&extension.as_str()) || VIDEO.contains(&extension.as_str())
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
}

// Folders first, then by name
fn list_dir(dir: &Path) -> Vec<Entry> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| !is_hidden(path))
        .take(MAX_ENTRIES)
        .collect();
    paths.sort_by_cached_key(|p| (!p.is_dir(), p.file_name().map(OsStr::to_os_string)));
    paths.into_iter().map(Entry::new).collect()
}

fn load_list(path: &Path) -> Vec<Entry> {
    fs::read(path)
        .unwrap_or_default()
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| Entry::new(PathBuf::from(OsString::from_vec(line.to_vec()))))
        .collect()
}

fn save_list(path: &Path, entries: &[Entry]) -> io::Result<()> {
    let mut bytes = Vec::new();
    for entry in entries {
        let name = entry.path.as_os_str().as_bytes();
        // A newline in a name would split into two entries
        if !name.contains(&b'\n') {
            bytes.extend_from_slice(name);
            bytes.push(b'\n');
        }
    }
    // Write aside then rename, so a crash can't leave half a file
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, path)
}

// One frame from a second into the video
fn thumbnail(path: &Path) -> Option<Cover> {
    let mut url = OsString::from("file:");
    url.push(path);
    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "quiet",
            "-nostdin",
            "-protocol_whitelist",
            "file,pipe",
        ])
        .args(["-ss", "1", "-i"])
        .arg(url)
        .args(["-frames:v", "1", "-vf", "scale=480:-2"])
        .args(["-f", "image2pipe", "-c:v", "png", "pipe:1"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Cover::from_bytes(&output.stdout)
}

fn load_preview(path: &Path) -> Preview {
    let mut preview = Preview::default();
    let Ok(meta) = fs::metadata(path) else {
        preview.lines.push("unreadable".into());
        return preview;
    };
    preview.lines.push(Entry::new(path.to_path_buf()).label);

    if meta.is_dir() {
        let inside = list_dir(path);
        preview.lines.push(format!("{} items", inside.len()));
        preview
            .lines
            .extend(inside.into_iter().take(40).map(|e| e.label));
        return preview;
    }
    // Pipes and devices could block forever, so they're never opened
    if !meta.is_file() {
        preview.lines.push("special file".into());
        return preview;
    }
    preview
        .lines
        .push(format!("{:.1} MB", meta.len() as f64 / 1_048_576.0));

    let extension = extension(path);
    if ["png", "jpg", "jpeg"].contains(&extension.as_str()) {
        if meta.len() <= MAX_IMAGE {
            preview.cover = fs::read(path).ok().and_then(|d| Cover::from_bytes(&d));
        }
    } else if AUDIO.contains(&extension.as_str()) {
        let tagged = File::open(path)
            .ok()
            .and_then(|mut file| lofty::read_from(&mut file).ok());
        if let Some(tag) = tagged
            .as_ref()
            .and_then(|t| t.primary_tag().or(t.first_tag()))
        {
            let fields = [
                ("title", tag.title()),
                ("artist", tag.artist()),
                ("album", tag.album()),
                ("genre", tag.genre()),
            ];
            for (name, value) in fields {
                if let Some(value) = value {
                    preview
                        .lines
                        .push(format!("{name}: {}", crate::clean(&value)));
                }
            }
            preview.cover = tag
                .pictures()
                .first()
                .and_then(|p| Cover::from_bytes(p.data()));
        }
    } else if VIDEO.contains(&extension.as_str()) {
        preview.cover = thumbnail(path);
    } else {
        let mut head = Vec::new();
        let read = File::open(path).and_then(|f| f.take(8192).read_to_end(&mut head));
        // A zero byte is a good sign the file isn't text
        if read.is_err() || head.contains(&0) {
            preview.lines.push("binary file".into());
        } else {
            let text = String::from_utf8_lossy(&head);
            preview
                .lines
                .extend(text.lines().take(60).map(crate::clean));
        }
    }
    preview
}

impl Browser {
    pub fn new() -> Self {
        let dir = home();
        let first = || ListState::default().with_selected(Some(0));
        Self {
            tab: FIND,
            files: list_dir(&dir),
            dir,
            results: None,
            playlist: load_list(&config_dir().join("playlist")),
            stars: load_list(&config_dir().join("stars")),
            lists: [first(), first(), first()],
            query: String::new(),
            typing: false,
            preview: Preview::default(),
            previewed: None,
            status: String::new(),
        }
    }

    // Returns what to play, or None when the user quits
    pub fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
    ) -> io::Result<Option<(Vec<PathBuf>, usize)>> {
        terminal.clear()?;
        if let Some(cover) = self.preview.cover.as_mut() {
            cover.reset();
        }
        loop {
            let mut art_area = Rect::default();
            terminal.draw(|frame| art_area = self.draw(frame))?;
            if let Some(cover) = self.preview.cover.as_mut() {
                cover.show(art_area)?;
            }

            // Previews load once you pause on a file, so scrolling stays fast
            if !event::poll(Duration::from_millis(150))? {
                self.refresh_preview()?;
                continue;
            }
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if let Some(outcome) = self.key(key) {
                        art::clear()?;
                        return Ok(match outcome {
                            Outcome::Quit => None,
                            Outcome::Play(queue, start) => Some((queue, start)),
                        });
                    }
                }
                Event::Resize(..) => {
                    if let Some(cover) = self.preview.cover.as_mut() {
                        cover.reset();
                    }
                }
                _ => {}
            }
        }
    }

    fn refresh_preview(&mut self) -> io::Result<()> {
        let current = self.current().map(|entry| entry.path.clone());
        if current != self.previewed {
            art::clear()?;
            self.preview = current.as_deref().map(load_preview).unwrap_or_default();
            self.previewed = current;
        }
        Ok(())
    }

    fn items(&self) -> &[Entry] {
        match self.tab {
            PLAYLIST => &self.playlist,
            STARRED => &self.stars,
            _ => self.results.as_deref().unwrap_or(&self.files),
        }
    }

    fn current(&self) -> Option<&Entry> {
        self.items().get(self.lists[self.tab].selected()?)
    }

    fn open(&mut self, dir: PathBuf) {
        self.files = list_dir(&dir);
        self.dir = dir;
        self.results = None;
        self.tab = FIND;
        self.lists[FIND] = ListState::default().with_selected(Some(0));
    }

    // Walks below the current folder without following symlinks
    fn search(&mut self) {
        let wanted = self.query.to_lowercase();
        let mut stack = vec![(self.dir.clone(), 0)];
        let (mut found, mut visits) = (Vec::new(), 0);

        'walk: while let Some((dir, depth)) = stack.pop() {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                visits += 1;
                if visits > MAX_VISITS || found.len() >= MAX_RESULTS {
                    break 'walk;
                }
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if is_hidden(&path) {
                    continue;
                }
                if kind.is_dir() && depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                } else if kind.is_file() && is_media(&path) {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.contains(&wanted) {
                        found.push(path);
                    }
                }
            }
        }

        found.sort();
        self.status = format!("{} found, backspace to go back", found.len());
        self.results = Some(found.into_iter().map(Entry::new).collect());
        self.lists[FIND] = ListState::default().with_selected(Some(0));
    }

    fn activate(&mut self) -> Option<Outcome> {
        let path = self.current()?.path.clone();
        if path.is_dir() {
            self.open(path);
            return None;
        }
        // Everything playable in this list becomes the queue
        let queue: Vec<PathBuf> = self
            .items()
            .iter()
            .filter(|e| is_media(&e.path))
            .map(|e| e.path.clone())
            .collect();
        match queue.iter().position(|p| *p == path) {
            Some(start) => Some(Outcome::Play(queue, start)),
            None => {
                self.status = "not a media file".into();
                None
            }
        }
    }

    fn save(&mut self) {
        let dir = config_dir();
        let saved = save_list(&dir.join("playlist"), &self.playlist)
            .and_then(|()| save_list(&dir.join("stars"), &self.stars));
        if let Err(err) = saved {
            self.status = format!("could not save: {err}");
        }
    }

    fn add_to_playlist(&mut self) {
        let Some(path) = self.current().map(|e| e.path.clone()) else {
            return;
        };
        // A folder adds all the media directly inside it
        let paths: Vec<PathBuf> = if path.is_dir() {
            list_dir(&path).into_iter().map(|e| e.path).collect()
        } else {
            vec![path]
        };
        let mut added = 0;
        for path in paths {
            let known = self.playlist.iter().any(|e| e.path == path);
            if is_media(&path) && !known && self.playlist.len() < MAX_ENTRIES {
                self.playlist.push(Entry::new(path));
                added += 1;
            }
        }
        self.status = format!("added {added}");
        self.save();
    }

    fn remove(&mut self) {
        let Some(index) = self.lists[self.tab].selected() else {
            return;
        };
        let list = match self.tab {
            PLAYLIST => &mut self.playlist,
            STARRED => &mut self.stars,
            // Nothing is ever deleted from disk
            _ => return,
        };
        if index < list.len() {
            list.remove(index);
            self.save();
        }
    }

    fn toggle_star(&mut self) {
        let target = match self.current() {
            Some(entry) if self.tab == FIND && entry.path.is_dir() => entry.path.clone(),
            _ => self.dir.clone(),
        };
        if let Some(index) = self.stars.iter().position(|e| e.path == target) {
            self.stars.remove(index);
            self.status = "unstarred".into();
        } else {
            self.stars.push(Entry::new(target));
            self.status = "starred".into();
        }
        self.save();
    }

    fn key(&mut self, key: KeyEvent) -> Option<Outcome> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(Outcome::Quit);
        }
        if self.typing {
            match key.code {
                KeyCode::Enter => {
                    self.typing = false;
                    self.search();
                }
                KeyCode::Esc => self.typing = false,
                KeyCode::Backspace => {
                    self.query.pop();
                }
                KeyCode::Char(c) if self.query.len() < 100 => self.query.push(c),
                _ => {}
            }
            return None;
        }

        self.status.clear();
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Some(Outcome::Quit),
            KeyCode::Tab => self.tab = (self.tab + 1) % 3,
            KeyCode::Char('1') => self.tab = PLAYLIST,
            KeyCode::Char('2') => self.tab = STARRED,
            KeyCode::Char('3') => self.tab = FIND,
            KeyCode::Up | KeyCode::Char('k') => self.lists[self.tab].select_previous(),
            KeyCode::Down | KeyCode::Char('j') => self.lists[self.tab].select_next(),
            KeyCode::Enter | KeyCode::Right => return self.activate(),
            KeyCode::Backspace | KeyCode::Left if self.tab == FIND => {
                if self.results.take().is_none() {
                    if let Some(parent) = self.dir.parent() {
                        self.open(parent.to_path_buf());
                    }
                }
            }
            KeyCode::Char('a') => self.add_to_playlist(),
            KeyCode::Char('d') => self.remove(),
            KeyCode::Char('s') => self.toggle_star(),
            KeyCode::Char('/') => {
                self.tab = FIND;
                self.typing = true;
                self.query.clear();
            }
            _ => {}
        }
        None
    }

    // Returns where the preview picture belongs
    fn draw(&mut self, frame: &mut Frame) -> Rect {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ASH))
            .title(Line::from(" bankai ").style(Style::new().fg(STRAW)));
        let area = frame.area();
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [left, right] =
            Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)])
                .spacing(2)
                .areas(inner);

        let rows = if self.preview.cover.is_some() {
            (left.width / 2).min(left.height / 2)
        } else {
            0
        };
        let [art, info] =
            Layout::vertical([Constraint::Length(rows), Constraint::Fill(1)]).areas(left);
        let text: Vec<Line> = self
            .preview
            .lines
            .iter()
            .map(|l| Line::from(l.as_str()))
            .collect();
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::new().fg(STEEL))
                .wrap(Wrap { trim: false }),
            info,
        );

        let [tabs, location, list, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(right);

        let titles = ["1 playlist", "2 starred", "3 find media"];
        frame.render_widget(
            Tabs::new(titles)
                .select(self.tab)
                .style(Style::new().fg(ASH))
                .highlight_style(Style::new().fg(STRAW).bold()),
            tabs,
        );

        let heading = if self.typing {
            format!("search: {}_", self.query)
        } else if !self.status.is_empty() {
            self.status.clone()
        } else {
            crate::clean(&self.dir.to_string_lossy())
        };
        frame.render_widget(
            Paragraph::new(heading).style(Style::new().fg(ASH)),
            location,
        );

        let labels: Vec<String> = self.items().iter().map(|e| e.label.clone()).collect();
        if !labels.is_empty() && self.lists[self.tab].selected().is_none() {
            self.lists[self.tab].select(Some(0));
        }
        let widget = List::new(labels)
            .style(Style::new().fg(STEEL))
            .highlight_style(Style::new().fg(STRAW).bold())
            .highlight_symbol("▌ ");
        frame.render_stateful_widget(widget, list, &mut self.lists[self.tab]);

        let keys = "enter open  ← back  / search  a add  d remove  s star  tab switch  q quit";
        frame.render_widget(Paragraph::new(keys).style(Style::new().fg(ASH)), help);

        art
    }
}
