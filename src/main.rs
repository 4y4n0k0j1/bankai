mod blade;
mod spectrum;
mod ui;
use rodio::{Decoder, DeviceSinkBuilder, Player, Source};
use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
// The length of the longest header we need to read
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
// output error messages to stderr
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

// Detects the media kind from the header bytes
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
// safe opening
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
//player
fn play(file: File, title: String, format: String) -> Result<(), BankaiError> {
    let source = Decoder::try_from(file)?;
    let total = source.total_duration();
    let samples = spectrum::shared_buffer();
    let mut analyzer = spectrum::Analyzer::new(samples.clone(), source.sample_rate().get());

    let mut device = DeviceSinkBuilder::open_default_sink()?;
    device.log_on_drop(false);
    let player = Player::connect_new(device.mixer());
    player.append(spectrum::Tap::new(source, samples));

    ui::run(
        &player,
        &ui::Track {
            title,
            format,
            total,
        },
        &mut analyzer,
    )?;
    Ok(())
}

fn display_title(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn run() -> Result<(), BankaiError> {
    let path = parse_args(env::args_os().skip(1))?;
    let (file, kind) = probe(&path)?;
    let format = format!("{kind:?}").to_lowercase();
    play(file, display_title(&path), format)
}
/*fn play(file: File) -> Result<(), BankaiError> {
    let source = Decoder::try_from(file)?;
    let mut device = DeviceSinkBuilder::open_default_sink()?;
    device.log_on_drop(false);

    let player = Player::connect_new(device.mixer());
    player.append(source);
    player.sleep_until_end();
    Ok(())
}*/
// entry point
fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<PathBuf, BankaiError> {
    match (args.next(), args.next()) {
        (Some(path), None) => Ok(PathBuf::from(path)),
        _ => Err(BankaiError::Usage),
    }
}

/*fn run() -> Result<(), BankaiError> {
    let path = parse_args(env::args_os().skip(1))?;
    let (file, kind) = probe(&path)?;
    println!("playing {path:?} ({kind:?})");
    play(file)
}*/

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("bankai: {err}");
            ExitCode::FAILURE
        }
    }
}

// Tests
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
