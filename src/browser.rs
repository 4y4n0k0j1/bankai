use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read};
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
use crate::playlists;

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

// The songs of one opened playlist, where no name means the unsaved one
struct View {
    name: Option<String>,
    files: Vec<Entry>,
}

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Off,
    Search,
    Name,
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
    stars: Vec<Entry>,
    // The list of playlists, where an empty path is the unsaved one
    overview: Vec<Entry>,
    view: Option<View>,
    // The temporary playlist, which only lives in memory
    queue: Vec<PathBuf>,
    lists: [ListState; 3],
    input: Input,
    text: String,
    preview: Preview,
    previewed: Option<(usize, PathBuf)>,
    // A playlist waiting for a second d before it is deleted
    confirm: Option<String>,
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

fn first_row() -> ListState {
    ListState::default().with_selected(Some(0))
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

fn paths_of(entries: &[Entry]) -> Vec<PathBuf> {
    entries.iter().map(|e| e.path.clone()).collect()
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
        let stars = playlists::read_paths(&config_dir().join("stars"));
        let mut browser = Self {
            tab: FIND,
            files: list_dir(&dir),
            dir,
            results: None,
            stars: stars.into_iter().map(Entry::new).collect(),
            overview: Vec::new(),
            view: None,
            queue: Vec::new(),
            lists: [first_row(), first_row(), first_row()],
            input: Input::Off,
            text: String::new(),
            preview: Preview::default(),
            previewed: None,
            confirm: None,
            status: String::new(),
        };
        browser.refresh_overview();
        browser
    }

    // Keeps what was just played, so it can still be saved
    pub fn set_current(&mut self, queue: Vec<PathBuf>) {
        self.queue = queue;
        self.view = None;
        self.preview = Preview::default();
        self.previewed = None;
        self.refresh_overview();
    }

    fn refresh_overview(&mut self) {
        let mut overview = Vec::new();
        if !self.queue.is_empty() {
            overview.push(Entry {
                path: PathBuf::new(),
                label: format!("● current, not saved ({})", self.queue.len()),
            });
        }
        overview.extend(playlists::list().into_iter().map(|name| Entry {
            label: format!("≡ {name}"),
            path: name.into(),
        }));
        self.overview = overview;
    }

    fn songs_of(&self, playlist: &Path) -> Vec<PathBuf> {
        if playlist.as_os_str().is_empty() {
            self.queue.clone()
        } else {
            playlists::load(&playlist.to_string_lossy())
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
        let current = self.current().map(|e| (self.tab, e.path.clone()));
        if current == self.previewed {
            return Ok(());
        }
        art::clear()?;
        self.preview = match &current {
            // A playlist previews as the songs inside it
            Some((PLAYLIST, path)) if self.view.is_none() => {
                let songs = self.songs_of(path);
                let mut lines = vec![format!("{} songs", songs.len())];
                lines.extend(songs.into_iter().take(40).map(|p| Entry::new(p).label));
                Preview { lines, cover: None }
            }
            Some((_, path)) => load_preview(path),
            None => Preview::default(),
        };
        self.previewed = current;
        Ok(())
    }

    fn items(&self) -> &[Entry] {
        match self.tab {
            PLAYLIST => self
                .view
                .as_ref()
                .map_or(self.overview.as_slice(), |v| v.files.as_slice()),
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
        self.lists[FIND] = first_row();
    }

    // Walks below the current folder without following symlinks
    fn search(&mut self) {
        let wanted = self.text.to_lowercase();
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
        self.lists[FIND] = first_row();
    }

    fn activate(&mut self) -> Option<Outcome> {
        let index = self.lists[self.tab].selected()?;
        let path = self.current()?.path.clone();

        if self.tab == PLAYLIST {
            // Inside a playlist, the whole list plays from the chosen song
            if let Some(view) = &self.view {
                return Some(Outcome::Play(paths_of(&view.files), index));
            }
            let name = (!path.as_os_str().is_empty()).then(|| path.to_string_lossy().into_owned());
            let files = self.songs_of(&path).into_iter().map(Entry::new).collect();
            self.view = Some(View { name, files });
            self.lists[PLAYLIST] = first_row();
            return None;
        }

        if path.is_dir() {
            self.open(path);
            None
        } else if is_media(&path) {
            // A fresh temporary playlist holding just this file
            Some(Outcome::Play(vec![path], 0))
        } else {
            self.status = "not a media file".into();
            None
        }
    }

    // Adds to the temporary playlist without playing
    fn add(&mut self) {
        let Some(path) = self.current().map(|e| e.path.clone()) else {
            return;
        };
        // A folder adds all the media directly inside it
        let paths = if path.is_dir() {
            paths_of(&list_dir(&path))
        } else {
            vec![path]
        };
        let before = self.queue.len();
        for path in paths {
            if is_media(&path) && !self.queue.contains(&path) && self.queue.len() < MAX_ENTRIES {
                self.queue.push(path);
            }
        }
        self.status = format!("added {}", self.queue.len() - before);
        self.refresh_overview();
    }

    fn save_stars(&mut self) {
        let file = config_dir().join("stars");
        if let Err(err) = playlists::write_paths(&file, &paths_of(&self.stars)) {
            self.status = format!("could not save: {err}");
        }
    }

    // Removes list entries only, never files from your disk
    fn remove(&mut self, confirm: Option<String>) {
        let Some(index) = self.lists[self.tab].selected() else {
            return;
        };
        if self.tab == STARRED && index < self.stars.len() {
            self.stars.remove(index);
            self.save_stars();
            return;
        }
        if self.tab != PLAYLIST {
            return;
        }

        if let Some(view) = self.view.as_mut() {
            if index >= view.files.len() {
                return;
            }
            view.files.remove(index);
            let songs = paths_of(&view.files);
            match &view.name {
                Some(name) => {
                    if let Err(err) = playlists::save(name, &songs) {
                        self.status = format!("could not save: {err}");
                    }
                }
                None => self.queue = songs,
            }
        } else {
            let Some(path) = self.current().map(|e| e.path.clone()) else {
                return;
            };
            let name = path.to_string_lossy().into_owned();
            if name.is_empty() {
                self.queue.clear();
            } else if confirm.as_ref() == Some(&name) {
                if let Err(err) = playlists::delete(&name) {
                    self.status = format!("could not delete: {err}");
                }
            } else {
                self.status = format!("press d again to delete {name}");
                self.confirm = Some(name);
            }
        }
        self.previewed = None;
        self.refresh_overview();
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
        self.save_stars();
    }

    // Keys while typing a search or a playlist name
    fn type_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Enter => {
                let finished = self.input;
                self.input = Input::Off;
                if finished == Input::Search {
                    self.search();
                } else {
                    self.status = match playlists::save(&self.text, &self.queue) {
                        Ok(name) => format!("saved as {name}"),
                        Err(err) => format!("not saved: {err}"),
                    };
                    self.refresh_overview();
                }
            }
            KeyCode::Esc => self.input = Input::Off,
            KeyCode::Backspace => {
                self.text.pop();
            }
            KeyCode::Char(c) if self.text.len() < 60 => self.text.push(c),
            _ => {}
        }
    }

    fn key(&mut self, key: KeyEvent) -> Option<Outcome> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(Outcome::Quit);
        }
        if self.input != Input::Off {
            self.type_key(key.code);
            return None;
        }

        // Any other key cancels a pending delete
        let confirm = self.confirm.take();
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
            KeyCode::Backspace | KeyCode::Left if self.tab == PLAYLIST => {
                self.view = None;
                self.lists[PLAYLIST] = first_row();
                self.refresh_overview();
            }
            KeyCode::Backspace | KeyCode::Left if self.tab == FIND => {
                if self.results.take().is_none() {
                    if let Some(parent) = self.dir.parent() {
                        self.open(parent.to_path_buf());
                    }
                }
            }
            KeyCode::Char('a') => self.add(),
            KeyCode::Char('d') => self.remove(confirm),
            KeyCode::Char('s') => self.toggle_star(),
            KeyCode::Char('w') if self.queue.is_empty() => {
                self.status = "nothing to save yet".into();
            }
            KeyCode::Char('w') => {
                self.input = Input::Name;
                self.text.clear();
            }
            KeyCode::Char('/') => {
                self.tab = FIND;
                self.input = Input::Search;
                self.text.clear();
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

        let heading = match self.input {
            Input::Search => format!("search: {}_", self.text),
            Input::Name => format!("playlist name: {}_", self.text),
            Input::Off if !self.status.is_empty() => self.status.clone(),
            Input::Off => match (self.tab, &self.view) {
                (PLAYLIST, Some(view)) => view.name.clone().unwrap_or_else(|| "current".into()),
                (PLAYLIST, None) => "your playlists".into(),
                _ => crate::clean(&self.dir.to_string_lossy()),
            },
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

        let keys = match self.tab {
            PLAYLIST => "enter open/play  ← back  d remove or delete  w save current  q quit",
            STARRED => "enter open  d unstar  tab switch  q quit",
            _ => "enter play  ← up  / search  a add to current  s star  w save  q quit",
        };
        frame.render_widget(Paragraph::new(keys).style(Style::new().fg(ASH)), help);

        art
    }
}
