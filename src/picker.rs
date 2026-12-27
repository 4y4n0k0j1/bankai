use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Borders, List, ListState, Paragraph};

use crate::playlists;

const STEEL: Color = Color::Rgb(0xC9, 0xD1, 0xD9);
const STRAW: Color = Color::Rgb(0xD6, 0xB2, 0x5E);
const ASH: Color = Color::Rgb(0x5C, 0x63, 0x70);
const MAX_ENTRIES: usize = 5_000;
const MEDIA: [&str; 8] = ["mp3", "flac", "wav", "ogg", "m4a", "mp4", "mkv", "webm"];

struct Entry {
    path: PathBuf,
    is_dir: bool,
    label: String,
}

// The small file manager beside the player
#[derive(Default)]
pub struct Picker {
    open: bool,
    dir: PathBuf,
    entries: Vec<Entry>,
    list: ListState,
    // The current playlist, copied here so it can be saved
    queue: Vec<PathBuf>,
    // Songs waiting to join the playlist
    added: Vec<PathBuf>,
    // Holds the name while you type it
    naming: Option<String>,
    note: String,
}

fn is_media(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| MEDIA.contains(&e.to_ascii_lowercase().as_str()))
}

// Folders first, and only things that can be opened or played
fn read(dir: &Path) -> Vec<Entry> {
    let Ok(found) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = found
        .flatten()
        .filter(|e| !e.file_name().as_encoded_bytes().starts_with(b"."))
        .take(MAX_ENTRIES)
        .filter_map(|e| {
            let path = e.path();
            let is_dir = path.is_dir();
            if !is_dir && !is_media(&path) {
                return None;
            }
            let mark = if is_dir { "▸" } else { "♪" };
            let label = format!("{mark} {}", crate::clean(&e.file_name().to_string_lossy()));
            Some(Entry {
                path,
                is_dir,
                label,
            })
        })
        .collect();
    entries.sort_by(|a, b| (!a.is_dir, &a.path).cmp(&(!b.is_dir, &b.path)));
    entries
}

impl Picker {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.note.clear();
        if self.open && self.dir.as_os_str().is_empty() {
            self.enter(env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from));
        }
    }

    pub fn set_queue(&mut self, queue: &[PathBuf]) {
        self.queue = queue.to_vec();
    }

    // Hands over the new songs and empties the waiting list
    pub fn take_added(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.added)
    }

    fn enter(&mut self, dir: PathBuf) {
        self.entries = read(&dir);
        self.dir = dir;
        self.list = ListState::default().with_selected(Some(0));
    }

    fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.added.extend(paths.into_iter().take(MAX_ENTRIES));
        self.note = "added".into();
    }

    fn save(&mut self, name: &str) {
        let songs: Vec<PathBuf> = self.queue.iter().chain(&self.added).cloned().collect();
        self.note = match playlists::save(name, &songs) {
            Ok(name) => format!("saved as {name}"),
            Err(err) => format!("not saved: {err}"),
        };
    }

    // Returns true when the key was meant for the panel
    pub fn key(&mut self, code: KeyCode) -> bool {
        // While naming, every key is text
        if let Some(name) = self.naming.as_mut() {
            match code {
                KeyCode::Enter => {
                    let name = self.naming.take().unwrap_or_default();
                    self.save(&name);
                }
                KeyCode::Esc => self.naming = None,
                KeyCode::Backspace => {
                    name.pop();
                }
                KeyCode::Char(c) if name.len() < 60 => name.push(c),
                _ => {}
            }
            return true;
        }

        let selected = self
            .list
            .selected()
            .and_then(|i| self.entries.get(i))
            .map(|e| (e.path.clone(), e.is_dir));

        match code {
            KeyCode::Tab | KeyCode::Esc | KeyCode::Char('q') => self.open = false,
            KeyCode::Char('w') => self.naming = Some(String::new()),
            KeyCode::Up | KeyCode::Char('k') => self.list.select_previous(),
            KeyCode::Down | KeyCode::Char('j') => self.list.select_next(),
            KeyCode::Left | KeyCode::Backspace => {
                if let Some(parent) = self.dir.parent() {
                    self.enter(parent.to_path_buf());
                }
            }
            KeyCode::Enter | KeyCode::Right => match selected {
                Some((path, true)) => self.enter(path),
                Some((path, false)) => self.add([path]),
                None => {}
            },
            KeyCode::Char('a') => match selected {
                // A folder adds the media directly inside it
                Some((path, true)) => {
                    let songs = read(&path).into_iter().filter(|e| !e.is_dir);
                    self.add(songs.map(|e| e.path));
                }
                Some((path, false)) => self.add([path]),
                None => {}
            },
            // Space, n, p and the rest still control the player
            _ => return false,
        }
        true
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let block = Block::new()
            .borders(Borders::LEFT)
            .border_style(Style::new().fg(ASH));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [head, list] =
            Layout::vertical([Constraint::Length(4), Constraint::Fill(1)]).areas(inner);
        let prompt = match &self.naming {
            Some(name) => format!("name: {name}_"),
            None if self.note.is_empty() => "w saves this playlist".into(),
            None => self.note.clone(),
        };
        let title = format!(
            " playlist: {} songs\n {prompt}\n {}",
            self.queue.len() + self.added.len(),
            crate::clean(&self.dir.to_string_lossy())
        );
        frame.render_widget(Paragraph::new(title).style(Style::new().fg(ASH)), head);

        let labels: Vec<&str> = self.entries.iter().map(|e| e.label.as_str()).collect();
        let widget = List::new(labels)
            .style(Style::new().fg(STEEL))
            .highlight_style(Style::new().fg(STRAW).bold())
            .highlight_symbol("▌ ");
        frame.render_stateful_widget(widget, list, &mut self.list);
    }
}
