mod art;
mod blade;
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
use rodio::{Decoder, DeviceSinkBuilder, Player, Source};

const HEADER_LEN: u64 = 12;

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
            Self::Usage => write!(f, "usage: bankai <file>"),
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

fn play(file: File, mut track: ui::Track) -> Result<(), BankaiError> {
    let source = Decoder::try_from(file)?;
    track.total = source.total_duration();
    let samples = spectrum::shared_buffer();
    let mut analyzer = spectrum::Analyzer::new(samples.clone(), source.sample_rate().get());

    let mut device = DeviceSinkBuilder::open_default_sink()?;
    device.log_on_drop(false);
    let player = Player::connect_new(device.mixer());
    player.append(spectrum::Tap::new(source, samples));

    ui::run(&player, &track, &mut analyzer)?;
    Ok(())
}

fn display_title(path: &Path) -> String {
    clean(&path.file_stem().unwrap_or_default().to_string_lossy())
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<PathBuf, BankaiError> {
    match (args.next(), args.next()) {
        (Some(path), None) => Ok(PathBuf::from(path)),
        _ => Err(BankaiError::Usage),
    }
}

fn run() -> Result<(), BankaiError> {
    let path = parse_args(env::args_os().skip(1))?;
    let (mut file, kind) = probe(&path)?;
    let tags = read_tags(&mut file);
    file.rewind()?;

    let track = ui::Track {
        title: tags.title.unwrap_or_else(|| display_title(&path)),
        artist: tags.artist.unwrap_or_else(|| "unknown artist".into()),
        format: format!("{kind:?}").to_lowercase(),
        cover: tags.cover,
        total: None,
    };
    play(file, track)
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
