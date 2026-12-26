mod art;
mod blade;
mod media;
mod spectrum;
mod ui;

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lofty::file::TaggedFileExt;
use lofty::tag::Accessor;
use ratatui::DefaultTerminal;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};

const HEADER_LEN: u64 = 12;
const MAX_QUEUE: usize = 10_000;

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
    Usage,
    Io(io::Error),
    NotRegularFile,
    Unsupported,
    Device(rodio::DeviceSinkError),
    Decode(rodio::decoder::DecoderError),
}

impl fmt::Display for BankaiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => write!(f, "usage: bankai <file or folder>..."),
            Self::Io(err) => write!(f, "{err}"),
            Self::NotRegularFile => write!(f, "not a regular file"),
            Self::Unsupported => write!(f, "unsupported format"),
            Self::Device(err) => write!(f, "audio device: {err}"),
            Self::Decode(err) => write!(f, "decode: {err}"),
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

#[derive(Default)]
struct Tags {
    title: Option<String>,
    artist: Option<String>,
    cover: Option<Vec<u8>>,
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
    Tags {
        title: tag.title().map(|t| clean(&t)).filter(|t| !t.is_empty()),
        artist: tag.artist().map(|a| clean(&a)).filter(|a| !a.is_empty()),
        cover: tag.pictures().first().map(|p| p.data().to_vec()),
    }
}

fn display_title(path: &Path) -> String {
    clean(&path.file_stem().unwrap_or_default().to_string_lossy())
}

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
    if queue.is_empty() {
        return Err(BankaiError::Usage);
    }
    Ok(queue)
}

fn play_track(
    terminal: &mut DefaultTerminal,
    device: &MixerDeviceSink,
    path: &Path,
    position: String,
    paused: bool,
    volume: &mut f32,
    media: &mut Option<media::Media>,
) -> Result<ui::Action, BankaiError> {
    let (mut file, kind) = probe(path)?;
    let tags = read_tags(&mut file);
    // Reading tags moved the cursor and the decoder needs byte zero
    file.rewind()?;
    let source = Decoder::try_from(file)?;

    let track = ui::Track {
        title: tags.title.unwrap_or_else(|| display_title(path)),
        artist: tags.artist.unwrap_or_else(|| "unknown artist".into()),
        format: format!("{kind:?}").to_lowercase(),
        position,
        cover: tags.cover,
        // Read now because the source is moved into the player below
        total: source.total_duration(),
    };

    // The tap and the analyser share this buffer to feed the spectrum
    let samples = spectrum::shared_buffer();
    let mut analyzer = spectrum::Analyzer::new(samples.clone(), source.sample_rate().get());

    let player = Player::connect_new(device.mixer());
    player.set_volume(*volume);
    // Paused before the song is queued so no sound leaks out
    if paused {
        player.pause();
    }
    player.append(spectrum::Tap::new(source, samples));

    let action = ui::run(terminal, &player, &track, &mut analyzer, media)?;
    // Carry the volume over to the next track
    *volume = player.volume();
    Ok(action)
}

fn play_queue(
    terminal: &mut DefaultTerminal,
    device: &MixerDeviceSink,
    queue: &[PathBuf],
) -> Result<(), BankaiError> {
    let (mut index, mut volume) = (0, 1.0);
    let (mut forward, mut paused) = (true, false);
    let mut failures = 0;
    // Created once so the player stays on the bus between tracks
    let mut media = media::Media::new();

    loop {
        let position = format!("{}/{}", index + 1, queue.len());
        match play_track(
            terminal,
            device,
            &queue[index],
            position,
            paused,
            &mut volume,
            &mut media,
        ) {
            Ok(ui::Action::Quit) => return Ok(()),
            Ok(action) => {
                forward = matches!(action, ui::Action::Next);
                paused = false;
                failures = 0;
            }
            Err(err) => {
                failures += 1;
                // Give up when nothing plays, otherwise the loop would spin forever
                if failures > queue.len() {
                    return Err(err);
                }
            }
        }

        if forward {
            // The remainder wraps the last track back to the first
            index = (index + 1) % queue.len();
            // Wait sheathed at the top of the playlist
            paused |= index == 0;
        } else if index > 0 {
            index -= 1;
        } else {
            // Nothing before the first track, so turn around
            forward = true;
        }
    }
}

fn run() -> Result<(), BankaiError> {
    let queue = collect_queue(env::args_os().skip(1))?;
    let mut device = DeviceSinkBuilder::open_default_sink()?;
    device.log_on_drop(false);

    let mut terminal = ratatui::try_init()?;
    let result = play_queue(&mut terminal, &device, &queue);
    ratatui::restore();
    result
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
}
