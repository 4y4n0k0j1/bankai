use std::env;
use std::path::PathBuf;

use landlock::{
    ABI, Access, AccessFs, AccessNet, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetError,
    RulesetStatus, path_beneath_rules,
};

// Returns false when the kernel can't enforce any of it
pub fn lock(media: &[PathBuf]) -> Result<bool, RulesetError> {
    let abi = ABI::V5;
    let home = PathBuf::from(env::var_os("HOME").unwrap_or_default());

    // System libraries and audio settings
    let mut readable: Vec<PathBuf> = ["/usr", "/etc", "/proc", "/sys"]
        .iter()
        .map(PathBuf::from)
        .collect();
    for config in [
        ".asoundrc",
        ".config/alsa",
        ".config/pipewire",
        ".config/pulse",
    ] {
        readable.push(home.join(config));
    }
    // Holds the audio server and D-Bus sockets
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        readable.push(runtime.into());
    }
    // Only the queued songs, not the rest of their folders
    readable.extend_from_slice(media);

    // The terminal and sound cards need writing and device controls
    let devices = ["/dev/tty", "/dev/snd", "/dev/null", "/dev/urandom"];
    let device_access = AccessFs::from_read(abi) | AccessFs::WriteFile | AccessFs::IoctlDev;

    let status = Ruleset::default()
        .handle_access(AccessFs::from_all(abi))?
        // Handled with no allow rules, so all TCP is denied
        .handle_access(AccessNet::from_all(abi))?
        .create()?
        .add_rules(path_beneath_rules(readable, AccessFs::from_read(abi)))?
        .add_rules(path_beneath_rules(devices, device_access))?
        // Shared memory used by some audio servers
        .add_rules(path_beneath_rules(["/dev/shm"], AccessFs::from_all(abi)))?
        .restrict_self()?;

    Ok(status.ruleset != RulesetStatus::NotEnforced)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_files_outside_the_queue() {
        let outside = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        // Landlock is per thread, so the other tests stay unaffected
        if lock(&[]).unwrap() {
            assert!(std::fs::read(outside).is_err());
        }
    }
}
