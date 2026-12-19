//! Guest agent revision stamps for Firecracker rootfs images.
//!
//! `agentkernel setup` bakes the guest agent into each rootfs once. Without a
//! stamp, an upgrade can't tell that an installed rootfs still runs an older
//! guest agent, and the host sees that only as a vsock read timeout.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Short fingerprint of the guest agent sources embedded in this build.
///
/// `setup` stamps it next to the built agent binary and next to each rootfs,
/// so an upgrade can tell when an installed rootfs still carries an older
/// guest agent. An older agent can drop requests it does not understand,
/// which shows up on the host as a 30 s vsock "Read timeout" during start.
pub fn guest_agent_revision() -> String {
    let mut hasher = Sha256::new();
    for source in [
        include_str!("embedded/guest_agent_cargo.toml"),
        include_str!("embedded/guest_agent_main.rs"),
        include_str!("embedded/guest_agent_pty.rs"),
    ] {
        hasher.update((source.len() as u64).to_le_bytes());
        hasher.update(source.as_bytes());
    }
    hex::encode(&hasher.finalize()[..8])
}

/// Stamp file recording which guest agent revision a file was built with.
pub fn agent_revision_stamp_path(artifact: &Path) -> PathBuf {
    let mut name = artifact.as_os_str().to_os_string();
    name.push(".agent-revision");
    PathBuf::from(name)
}

/// The guest agent revision recorded for `artifact`, if any.
pub fn recorded_agent_revision(artifact: &Path) -> Option<String> {
    std::fs::read_to_string(agent_revision_stamp_path(artifact))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Whether `artifact` was stamped with this build's guest agent revision.
pub fn has_current_agent_revision(artifact: &Path) -> bool {
    recorded_agent_revision(artifact).as_deref() == Some(guest_agent_revision().as_str())
}

pub fn write_agent_revision_stamp(artifact: &Path) -> Result<()> {
    let stamp = agent_revision_stamp_path(artifact);
    std::fs::write(&stamp, format!("{}\n", guest_agent_revision()))
        .with_context(|| format!("Failed to write {}", stamp.display()))
}

/// Installed rootfs runtimes whose guest agent is older than this build
/// (or has no stamp because it predates stamping).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_is_stable_short_hex() {
        let revision = guest_agent_revision();
        assert_eq!(revision.len(), 16);
        assert!(revision.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(revision, guest_agent_revision());
    }

    #[test]
    fn stamp_round_trip_detects_stale_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        let rootfs = dir.path().join("base.ext4");
        std::fs::write(&rootfs, b"rootfs").unwrap();

        assert_eq!(recorded_agent_revision(&rootfs), None);
        assert!(!has_current_agent_revision(&rootfs));

        std::fs::write(agent_revision_stamp_path(&rootfs), "0123456789abcdef\n").unwrap();
        assert_eq!(
            recorded_agent_revision(&rootfs).as_deref(),
            Some("0123456789abcdef")
        );
        assert!(!has_current_agent_revision(&rootfs));

        write_agent_revision_stamp(&rootfs).unwrap();
        assert!(has_current_agent_revision(&rootfs));
        assert_eq!(
            agent_revision_stamp_path(&rootfs),
            dir.path().join("base.ext4.agent-revision")
        );
    }
}
