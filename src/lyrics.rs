use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use ratatui::style::{Color, Style};
use ratatui::text::Line;
use serde_json::Value;

const MAX_LINES: usize = 2_000;
const MAX_FILE: u64 = 256 * 1024;
const MAX_REPLY: u64 = 2 * 1024 * 1024;
const AGENT: &str = "bankai/0.1 (personal terminal media player)";

// What we know about a song when asking for its words
pub struct Song {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration: Option<Duration>,
}

#[derive(Default)]
struct Content {
    // Plain lyrics carry a zero time on every line
    lines: Vec<(Duration, String)>,
    synced: bool,
}

// Filled at once from disk, or later by the download thread
#[derive(Default)]
pub struct Lyrics {
    content: Arc<OnceLock<Content>>,
}

// Reads "01:23.45", and returns None for labels such as "ar:Name"
fn timestamp(tag: &str) -> Option<Duration> {
    let (minutes, seconds) = tag.split_once(':')?;
    let minutes: u32 = minutes.parse().ok()?;
    let seconds: f64 = seconds.parse().ok()?;
    let seconds = Duration::try_from_secs_f64(seconds).ok()?;
    Some(Duration::from_secs(u64::from(minutes) * 60).saturating_add(seconds))
}

fn parse(text: &str) -> Content {
    let (mut timed, mut plain) = (Vec::new(), Vec::new());
    // Some taggers separate lines with a lone carriage return
    let text = text.replace("\r\n", "\n").replace('\r', "\n");

    for line in text.lines().take(MAX_LINES) {
        let mut rest = line.trim();
        let mut times = Vec::new();
        // One line can start with several timestamps, such as a chorus
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(time) = timestamp(tag) {
                times.push(time);
            }
            rest = after;
        }
        let words = crate::clean(rest);
        if times.is_empty() {
            plain.push((Duration::ZERO, words));
        } else {
            timed.extend(times.into_iter().take(16).map(|t| (t, words.clone())));
        }
    }

    let synced = !timed.is_empty();
    if synced {
        timed.sort_by_key(|(time, _)| *time);
    }
    Content {
        lines: if synced { timed } else { plain },
        synced,
    }
}

// A .lrc file with the same name as the song
fn sidecar(path: &Path) -> Option<String> {
    let file = path.with_extension("lrc");
    let meta = fs::metadata(&file).ok()?;
    // Regular and small, so a pipe or a huge file can't stall the player
    (meta.is_file() && meta.len() <= MAX_FILE).then(|| fs::read_to_string(file).ok())?
}

// FNV-1a gives the same name every run, and hex can't escape the cache folder
fn cache_name(artist: &str, title: &str, seconds: u64) -> String {
    let key = format!("{artist}\0{title}\0{seconds}");
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}.lrc")
}

// Ok(None) means the service has nothing, Err means we couldn't ask
fn get(agent: &ureq::Agent, url: &str, query: &[(&str, &str)]) -> Result<Option<Value>, ()> {
    let mut request = agent.get(url);
    for (name, value) in query {
        // The library escapes values, so a song title can't alter the address
        request = request.query(*name, *value);
    }
    match request.call() {
        Ok(mut response) => {
            let text = response
                .body_mut()
                .with_config()
                .limit(MAX_REPLY)
                .read_to_string()
                .map_err(drop)?;
            serde_json::from_str(&text).map(Some).map_err(drop)
        }
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(_) => Err(()),
    }
}

// Timed words are preferred over plain ones
fn words(reply: &Value) -> String {
    ["syncedLyrics", "plainLyrics"]
        .iter()
        .filter_map(|key| reply.get(key).and_then(Value::as_str))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn fetch(artist: &str, title: &str, album: &str, seconds: u64) -> Result<String, ()> {
    let config = ureq::Agent::config_builder()
        // Refuses plain HTTP and never follows a redirect to another site
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent(AGENT)
        .build();
    let agent: ureq::Agent = config.into();

    let length = seconds.to_string();
    let exact = [
        ("artist_name", artist),
        ("track_name", title),
        ("album_name", album),
        ("duration", length.as_str()),
    ];
    if let Some(reply) = get(&agent, "https://lrclib.net/api/get", &exact)? {
        return Ok(words(&reply));
    }

    // Looser search, accepting only a version of nearly the same length
    let loose = [("artist_name", artist), ("track_name", title)];
    let reply = get(&agent, "https://lrclib.net/api/search", &loose)?;
    let found = reply.as_ref().and_then(Value::as_array).and_then(|all| {
        all.iter().find(|hit| {
            let length = hit.get("duration").and_then(Value::as_f64);
            length.is_some_and(|d| (d - seconds as f64).abs() <= 3.0)
        })
    });
    Ok(found.map(words).unwrap_or_default())
}

// Write aside then rename, so a crash can't leave half a file
fn save(file: &Path, text: &str) {
    let temporary = file.with_extension("tmp");
    if fs::write(&temporary, text).is_ok() {
        let _ = fs::rename(temporary, file);
    }
}

impl Lyrics {
    fn ready(text: &str) -> Self {
        let content = OnceLock::from(parse(text));
        Self {
            content: Arc::new(content),
        }
    }

    pub fn find(path: &Path, embedded: Option<String>, song: Song) -> Self {
        if let Some(text) = sidecar(path).or(embedded) {
            return Self::ready(&text);
        }
        // The service needs all three to identify a song
        let (Some(artist), Some(title), Some(duration)) = (song.artist, song.title, song.duration)
        else {
            return Self::default();
        };
        let album = song.album.unwrap_or_default();
        let seconds = duration.as_secs();

        let folder: PathBuf = crate::browser::config_dir().join("lyrics");
        let file = folder.join(cache_name(&artist, &title, seconds));
        if let Ok(text) = fs::read_to_string(&file) {
            return Self::ready(&text);
        }
        if env::var_os("BANKAI_OFFLINE").is_some() {
            return Self::default();
        }

        let lyrics = Self::default();
        let content = Arc::clone(&lyrics.content);
        thread::spawn(move || {
            if let Ok(text) = fetch(&artist, &title, &album, seconds) {
                // An empty file records "none", so we don't ask again
                if fs::create_dir_all(&folder).is_ok() {
                    save(&file, &text);
                }
                let _ = content.set(parse(&text));
            }
        });
        lyrics
    }

    pub fn is_empty(&self) -> bool {
        self.content
            .get()
            .is_none_or(|c| c.lines.iter().all(|(_, words)| words.is_empty()))
    }

    // The lines that fit on screen at this moment
    pub fn view(&self, position: Duration, ratio: f64, height: u16) -> Vec<Line<'_>> {
        let Some(content) = self.content.get() else {
            return Vec::new();
        };
        let height = usize::from(height);
        let current = content.current(position);
        let last_start = content.lines.len().saturating_sub(height);
        let start = match current {
            // Keeps the sung line in the middle
            Some(index) => index.saturating_sub(height / 2),
            // Plain lyrics scroll along with the song
            None if !content.synced => (last_start as f64 * ratio) as usize,
            None => 0,
        };

        content
            .lines
            .iter()
            .enumerate()
            .skip(start)
            .take(height)
            .map(|(i, (_, words))| {
                let style = if Some(i) == current {
                    Style::new().fg(Color::Rgb(0xD6, 0xB2, 0x5E)).bold()
                } else {
                    Style::new().fg(Color::Rgb(0x8A, 0x92, 0x9E))
                };
                Line::styled(words.as_str(), style)
            })
            .collect()
    }
}

impl Content {
    // The line being sung, if the lyrics are timed
    fn current(&self, position: Duration) -> Option<usize> {
        if !self.synced {
            return None;
        }
        // Binary search for the last line that has already started
        self.lines
            .partition_point(|(time, _)| *time <= position)
            .checked_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_timed_lines() {
        let content = parse("[ar:x]\n[00:10.00]second\r[00:05.00]first");
        assert_eq!(content.current(Duration::from_secs(1)), None);
        assert_eq!(content.current(Duration::from_secs(7)), Some(0));
        assert_eq!(content.current(Duration::from_secs(60)), Some(1));
    }

    #[test]
    fn cache_names_are_safe_file_names() {
        let name = cache_name("../..", "a/b", 10);
        assert!(!name.contains('/'));
        assert_eq!(name, cache_name("../..", "a/b", 10));
    }
}
