use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use landlock::{
    ABI, Access, AccessFs, AccessNet, NetPort, Ruleset, RulesetAttr, RulesetCreatedAttr,
    RulesetError, RulesetStatus, path_beneath_rules,
};

// Returns false when the kernel can't enforce any of it
pub fn lock(media: &[PathBuf], config: &Path) -> Result<bool, RulesetError> {
    let abi = ABI::V5;
    let home = PathBuf::from(env::var_os("HOME").unwrap_or_default());

    let mut readable: Vec<PathBuf> = [
        "/usr",
        "/etc",
        "/proc",
        "/sys",
        "/mnt",
        "/media",
        "/run/media",
        // Where /etc/resolv.conf really lives, needed to look up names
        "/run/netconfig",
        "/run/NetworkManager",
        "/run/systemd/resolve",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    for extra in [
        ".asoundrc",
        ".config/alsa",
        ".config/pipewire",
        ".config/pulse",
    ] {
        readable.push(home.join(extra));
    }
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        readable.push(runtime.into());
    }
    // Hidden entries such as .ssh are deliberately left out
    if let Ok(entries) = fs::read_dir(&home) {
        readable.extend(
            entries
                .flatten()
                .filter(|e| !e.file_name().as_encoded_bytes().starts_with(b"."))
                .map(|e| e.path()),
        );
    }
    readable.extend_from_slice(media);

    let devices = ["/dev/tty", "/dev/snd", "/dev/null", "/dev/urandom"];
    let device_access = AccessFs::from_read(abi) | AccessFs::WriteFile | AccessFs::IoctlDev;

    let mut rules = Ruleset::default()
        .handle_access(AccessFs::from_all(abi))?
        .handle_access(AccessNet::from_all(abi))?
        .create()?
        // Home can be listed, which isn't the same as reading its files
        .add_rules(path_beneath_rules([&home], AccessFs::ReadDir))?
        .add_rules(path_beneath_rules(readable, AccessFs::from_read(abi)))?
        .add_rules(path_beneath_rules(devices, device_access))?
        .add_rules(path_beneath_rules(["/dev/shm"], AccessFs::from_all(abi)))?
        .add_rules(path_beneath_rules([config], AccessFs::from_all(abi)))?;

    // HTTPS is the only way out, and offline mode doesn't even get that
    if env::var_os("BANKAI_OFFLINE").is_none() {
        rules = rules.add_rule(NetPort::new(443, AccessNet::ConnectTcp))?;
    }

    let status = rules.restrict_self()?;
    Ok(status.ruleset != RulesetStatus::NotEnforced)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_files_outside_the_rules() {
        let outside = env::temp_dir().join(format!("bankai-test-{}", std::process::id()));
        fs::write(&outside, "secret").unwrap();
        // Landlock is per thread, so the other tests stay unaffected
        if lock(&[], Path::new("/nonexistent")).unwrap() {
            assert!(fs::read(&outside).is_err());
        }
    }
}
