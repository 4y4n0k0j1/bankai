mod art;
mod blade;
mod browser;
mod lyrics;
mod media;
mod picker;
mod sandbox;
mod spectrum;
mod ui;
mod video;

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lofty::file::TaggedFileExt;
use lofty::tag::{Accessor, ItemKey};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};

use ui::{Action, Repeat};

const HEADER_LEN: u64 = 12;
const MAX_QUEUE: usize = 10_000;
const MAX_LYRICS: u64 = 256 * 1024;

#[derive(Debug, PartialEq)]
enum MediaKind {
    Flac,
    Wav,
    Ogg,
    Mp3,
    Mp4,
    Matroska,
}

enum BankaiError {
    Io(io::Error),
    NotRegularFile,
    Unsupported,
    Device(rodio::DeviceSinkError),
    Decode(rodio::decoder::DecoderError),
    Sandbox(landlock::RulesetError),
}

impl fmt::Display for BankaiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::NotRegularFile => write!(f, "not a regular file"),
            Self::Unsupported => write!(f, "unsupported format"),
            Self::Device(err) => write!(f, "audio device: {err}"),
            Self::Decode(err) => write!(f, "decode: {err}"),
            Self::Sandbox(err) => write!(f, "sandbox: {err}"),
        }
    }
}

impl From<io::Error> for BankaiError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rodio::DeviceSinkError> for BankaiError {
    fn from(err: rodio::DeviceSinkError) -> Self {
        Self::Device(err)
    }
}

impl From<rodio::decoder::DecoderError> for BankaiError {
    fn from(err: rodio::decoder::DecoderError) -> Self {
        Self::Decode(err)
    }
}

impl From<landlock::RulesetError> for BankaiError {
    fn from(err: landlock::RulesetError) -> Self {
        Self::Sandbox(err)
    }
}

#[derive(Default)]
struct Tags {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    lyrics: Option<String>,
    cover: Option<Vec<u8>>,
}

// Everything that lives longer than one track
struct Session {
    device: MixerDeviceSink,
    media: Option<media::Media>,
    volume: f32,
    modes: ui::Modes,
    hide_blade: bool,
}

fn detect(header: &[u8]) -> Option<MediaKind> {
    match header {
        [b'f', b'L', b'a', b'C', ..] => Some(MediaKind::Flac),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'A',
            b'V',
            b'E',
            ..,
        ] => Some(MediaKind::Wav),
        [b'O', b'g', b'g', b'S', ..] => Some(MediaKind::Ogg),
        [b'I', b'D', b'3', ..] => Some(MediaKind::Mp3),
        // Bare MPEG layer III frame, masked so AAC doesn't match
        [0xFF, b, ..] if b & 0xE6 == 0xE2 => Some(MediaKind::Mp3),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some(MediaKind::Mp4),
        [0x1A, 0x45, 0xDF, 0xA3, ..] => Some(MediaKind::Matroska),
        _ => None,
    }
}

fn probe(path: &Path) -> Result<(File, MediaKind), BankaiError> {
    // Checked before opening because opening a FIFO would block forever
    if !fs::metadata(path)?.is_file() {
        return Err(BankaiError::NotRegularFile);
    }

    let mut file = File::open(path)?;

    // Checked again on the handle in case the path was swapped in between
    if !file.metadata()?.is_file() {
        return Err(BankaiError::NotRegularFile);
    }

    let mut header = Vec::new();
    (&file).take(HEADER_LEN).read_to_end(&mut header)?;
    let kind = detect(&header).ok_or(BankaiError::Unsupported)?;

    file.rewind()?;
    Ok((file, kind))
}

// Strips terminal control codes and caps the length
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(200).collect()
}

fn read_tags(file: &mut File) -> Tags {
    let Ok(tagged) = lofty::read_from(file) else {
        return Tags::default();
    };
    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return Tags::default();
    };
    let filled = |text: String| (!text.is_empty()).then_some(text);
    Tags {
        title: tag.title().and_then(|t| filled(clean(&t))),
        artist: tag.artist().and_then(|a| filled(clean(&a))),
        album: tag.album().and_then(|a| filled(clean(&a))),
        // Formats differ on which of the two keys holds the words
        lyrics: tag
            .get_string(ItemKey::Lyrics)
            .or_else(|| tag.get_string(ItemKey::UnsyncLyrics))
            .map(String::from),
        cover: tag.pictures().first().map(|p| p.data().to_vec()),
    }
}

// A .lrc file with the same name as the song
fn sidecar_lyrics(path: &Path) -> Option<String> {
    let file = path.with_extension("lrc");
    let meta = fs::metadata(&file).ok()?;
    // Regular and small, so a pipe or a huge file can't stall the player
    (meta.is_file() && meta.len() <= MAX_LYRICS).then(|| fs::read_to_string(file).ok())?
}

fn display_title(path: &Path) -> String {
    clean(&path.file_stem().unwrap_or_default().to_string_lossy())
}

// An empty queue is fine and opens the browser
fn collect_queue(args: impl Iterator<Item = OsString>) -> Result<Vec<PathBuf>, BankaiError> {
    let mut queue = Vec::new();
    for path in args.map(PathBuf::from) {
        if path.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(&path)?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|p| p.is_file())
                .take(MAX_QUEUE)
                .collect();
            files.sort();
            queue.extend(files);
        } else {
            queue.push(path);
        }
    }
    queue.truncate(MAX_QUEUE);
    Ok(queue)
}

// Fisher-Yates driven by a small xorshift generator, fine for music but not for secrets
fn shuffle(items: &mut [usize], seed: u64) {
    // Xorshift gets stuck on zero
    let mut state = seed | 1;
    for i in (1..items.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = (state % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

// Rebuilds the play order and returns where the current song now sits
fn reorder(order: &mut [usize], at: usize, shuffled: bool) -> usize {
    let current = order[at];
    if shuffled {
        // The current song stays first so it isn't played twice
        order.swap(0, at);
        let seed = RandomState::new().build_hasher().finish();
        shuffle(&mut order[1..], seed);
        0
    } else {
        order.sort_unstable();
        // Sorted again, so a song's position equals its index
        current
    }
}

// Where to go after a track, and whether to wait sheathed there
fn step(at: usize, len: usize, action: Action, repeat: Repeat) -> (usize, bool) {
    match action {
        // Repeat one only applies when the song ends by itself
        Action::Finished if repeat == Repeat::One => (at, false),
        Action::Previous => (at.saturating_sub(1), false),
        _ if at + 1 < len => (at + 1, false),
        _ => (0, repeat != Repeat::All),
    }
}

fn play_track(
    terminal: &mut DefaultTerminal,
    session: &mut Session,
    path: &Path,
    position: String,
    paused: bool,
) -> Result<Action, BankaiError> {
    let (mut file, kind) = probe(path)?;

    // These containers can hold video or plain audio, so ask ffprobe
    if matches!(kind, MediaKind::Mp4 | MediaKind::Matroska) {
        if let Some(info) = video::inspect(path) {
            return Ok(video::run(terminal, session, path, &info, paused)?);
        }
    }

    let tags = read_tags(&mut file);
    // Reading tags moved the cursor and the decoder needs byte zero
    file.rewind()?;
    let source = Decoder::try_from(file)?;

    // Your own .lrc file wins over whatever is in the tags
    let words = sidecar_lyrics(path).or(tags.lyrics).unwrap_or_default();
    let track = ui::Track {
        title: tags.title.unwrap_or_else(|| display_title(path)),
        artist: tags.artist.unwrap_or_else(|| "unknown artist".into()),
        album: tags.album.unwrap_or_default(),
        format: format!("{kind:?}").to_lowercase(),
        position,
        cover: tags.cover,
        lyrics: lyrics::Lyrics::parse(&words),
        // Read now because the source is moved into the player below
        total: source.total_duration(),
    };

    // The tap and the analyser share this buffer to feed the spectrum
    let samples = spectrum::shared_buffer();
    let mut analyzer = spectrum::Analyzer::new(samples.clone(), source.sample_rate().get());

    let player = Player::connect_new(session.device.mixer());
    player.set_volume(session.volume);
    // Paused before the song is queued so no sound leaks out
    if paused {
        player.pause();
    }
    player.append(spectrum::Tap::new(source, samples));

    let action = ui::run(
        terminal,
        &player,
        &track,
        &mut analyzer,
        &mut session.media,
        &mut session.modes,
    )?;
    session.volume = player.volume();
    Ok(action)
}

fn play_queue(
    terminal: &mut DefaultTerminal,
    session: &mut Session,
    queue: &mut Vec<PathBuf>,
    start: usize,
) -> Result<(), BankaiError> {
    // Shuffling rearranges these indices and leaves the queue itself alone
    let mut order: Vec<usize> = (0..queue.len()).collect();
    let (mut at, mut shuffled) = (start, false);
    let (mut forward, mut paused) = (true, false);
    let mut failures = 0;

    while at < queue.len() {
        let position = format!("{}/{}", at + 1, queue.len());
        let result = play_track(terminal, session, &queue[order[at]], position, paused);

        // Songs picked in the side panel join the end of the queue
        for path in session.modes.picker.take_added() {
            if queue.len() < MAX_QUEUE {
                order.push(queue.len());
                queue.push(path);
            }
        }

        let action = match result {
            Ok(Action::Quit) => return Ok(()),
            Ok(action) => {
                forward = action != Action::Previous;
                paused = false;
                failures = 0;
                action
            }
            Err(err) => {
                failures += 1;
                // Give up when nothing plays, otherwise the loop would spin forever
                if failures > queue.len() {
                    return Err(err);
                }
                // Nothing before the first track, so turn around
                if at == 0 {
                    forward = true;
                }
                // Skip the broken file in the direction of travel
                if forward {
                    Action::Next
                } else {
                    Action::Previous
                }
            }
        };

        // Apply a shuffle toggle before choosing the next song
        if shuffled != session.modes.shuffle {
            shuffled = session.modes.shuffle;
            at = reorder(&mut order, at, shuffled);
        }

        let (next, wait) = step(at, queue.len(), action, session.modes.repeat);
        at = next;
        paused |= wait;
    }
    Ok(())
}

// Switches between playing and browsing until the user quits the browser
fn app(
    terminal: &mut DefaultTerminal,
    session: &mut Session,
    queue: Vec<PathBuf>,
) -> io::Result<()> {
    let mut browser = browser::Browser::new();
    let mut next = (!queue.is_empty()).then_some((queue, 0));
    loop {
        if let Some((mut queue, start)) = next {
            if let Err(err) = play_queue(terminal, session, &mut queue, start) {
                browser.status = err.to_string();
            }
        }
        next = browser.run(terminal)?;
        if next.is_none() {
            return Ok(());
        }
    }
}

fn run() -> Result<(), BankaiError> {
    let queue = collect_queue(env::args_os().skip(1))?;
    let config = browser::config_dir();
    // Must exist before locking, since rules can only point at real paths
    fs::create_dir_all(&config)?;

    // Must come before any thread or ffmpeg process starts, so they inherit it
    if !sandbox::lock(&queue, &config)? {
        eprintln!("bankai: this kernel has no Landlock, running unsandboxed");
    }

    let mut device = DeviceSinkBuilder::open_default_sink()?;
    device.log_on_drop(false);
    let mut session = Session {
        device,
        media: media::Media::new(),
        volume: 1.0,
        modes: ui::Modes::default(),
        hide_blade: false,
    };

    let mut terminal = ratatui::try_init()?;
    // Lets the terminal report Ctrl+Shift combinations properly
    let _ = execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    let result = app(&mut terminal, &mut session, queue);
    let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    ratatui::restore();
    result.map_err(BankaiError::from)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("bankai: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_flac() {
        assert_eq!(detect(b"fLaC"), Some(MediaKind::Flac));
    }

    #[test]
    fn rejects_truncated_wav() {
        assert_eq!(detect(b"RIFF"), None);
    }

    #[test]
    fn rejects_aac_posing_as_mp3() {
        assert_eq!(detect(&[0xFF, 0xF1]), None);
    }

    #[test]
    fn shuffle_keeps_every_song() {
        let mut items: Vec<usize> = (0..50).collect();
        shuffle(&mut items, 42);
        items.sort_unstable();
        assert_eq!(items, (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn repeat_decides_what_happens_at_the_end() {
        assert_eq!(step(2, 3, Action::Finished, Repeat::Off), (0, true));
        assert_eq!(step(2, 3, Action::Finished, Repeat::All), (0, false));
        assert_eq!(step(1, 3, Action::Finished, Repeat::One), (1, false));
        assert_eq!(step(1, 3, Action::Next, Repeat::One), (2, false));
    }
}
