use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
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
}
// output error messages to stderr
impl fmt::Display for BankaiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => write!(f, "usage: bankai <file>"),
            Self::Io(err) => write!(f, "{err}"),
            Self::NotRegularFile => write!(f, "not a regular file"),
            Self::Unsupported => write!(f, "unsupported format"),
        }
    }
}

impl From<io::Error> for BankaiError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
// Detects the media kind from the header bytes
fn detect(header: &[u8]) -> Option<MediaKind> {
    match header {
        [b'f', b'L', b'a', b'C', ..] => Some(MediaKind::Flac),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => Some(MediaKind::Wav),
        [b'O', b'g', b'g', b'S', ..] => Some(MediaKind::Ogg),
        [b'I', b'D', b'3', ..] => Some(MediaKind::Mp3),
        [0xFF, b, ..] if b & 0xE6 == 0xE2 => Some(MediaKind::Mp3),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some(MediaKind::Mp4),
        [0x1A, 0x45, 0xDF, 0xA3, ..] => Some(MediaKind::Matroska),
        _ => None,
    }
}
// safe opening
fn probe(path: &Path) -> Result<MediaKind, BankaiError> {
    // Checked before opening because opening a FIFO would block forever
    if !fs::metadata(path)?.is_file() {
        return Err(BankaiError::NotRegularFile);
    }

    let file = File::open(path)?;

    // Checked again on the handle in case the path was swapped in between
    if !file.metadata()?.is_file() {
        return Err(BankaiError::NotRegularFile);
    }

    let mut header = Vec::new();
    (&file).take(HEADER_LEN).read_to_end(&mut header)?;

    detect(&header).ok_or(BankaiError::Unsupported)
}
// entry point
fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<PathBuf, BankaiError> {
    match (args.next(), args.next()) {
        (Some(path), None) => Ok(PathBuf::from(path)),
        _ => Err(BankaiError::Usage),
    }
}

fn run() -> Result<(), BankaiError> {
    let path = parse_args(env::args_os().skip(1))?;
    let kind = probe(&path)?;
    println!("{path:?}: {kind:?}");
    Ok(())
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