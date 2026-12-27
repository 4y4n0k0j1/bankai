use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 60;
const MAX_SONGS: usize = 10_000;

fn folder() -> PathBuf {
    crate::browser::config_dir().join("playlists")
}

// Only letters, digits, spaces, dashes and underscores, so a name can't leave the folder
pub fn clean_name(name: &str) -> Option<String> {
    let kept: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || " -_".contains(*c))
        .take(MAX_NAME)
        .collect();
    let kept = kept.trim();
    (!kept.is_empty()).then(|| kept.to_string())
}

// One path per line
pub fn read_paths(file: &Path) -> Vec<PathBuf> {
    fs::read(file)
        .unwrap_or_default()
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .take(MAX_SONGS)
        .map(|line| PathBuf::from(OsString::from_vec(line.to_vec())))
        .collect()
}

pub fn write_paths(file: &Path, paths: &[PathBuf]) -> io::Result<()> {
    let mut bytes = Vec::new();
    for path in paths {
        let name = path.as_os_str().as_bytes();
        // A newline in a name would split into two entries
        if !name.contains(&b'\n') {
            bytes.extend_from_slice(name);
            bytes.push(b'\n');
        }
    }
    // Write aside then rename, so a crash can't leave half a file
    let temporary = file.with_extension("tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, file)
}

pub fn list() -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        // Skips leftovers such as .tmp files
        .filter(|name| clean_name(name).as_ref() == Some(name))
        .collect();
    names.sort();
    names
}

pub fn load(name: &str) -> Vec<PathBuf> {
    match clean_name(name) {
        Some(clean) if clean == name => read_paths(&folder().join(clean)),
        _ => Vec::new(),
    }
}

// Returns the name actually used
pub fn save(name: &str, songs: &[PathBuf]) -> io::Result<String> {
    let name = clean_name(name).ok_or_else(|| io::Error::other("use letters or digits"))?;
    fs::create_dir_all(folder())?;
    write_paths(&folder().join(&name), songs)?;
    Ok(name)
}

// Removes the list only, never the songs
pub fn delete(name: &str) -> io::Result<()> {
    match clean_name(name) {
        Some(clean) if clean == name => fs::remove_file(folder().join(clean)),
        _ => Err(io::Error::other("no such playlist")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_escape_the_folder() {
        assert_eq!(clean_name("../../etc/x").as_deref(), Some("etcx"));
        assert_eq!(clean_name("..."), None);
    }
}
