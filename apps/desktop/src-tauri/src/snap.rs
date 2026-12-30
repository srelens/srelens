//! Whether this copy of srelens is the snap.

use std::path::{Path, PathBuf};

/// Where snapd mounts snaps: `/snap`, or on distributions that keep the root
/// directory to themselves (Fedora, Arch) under `/var/lib`.
const MOUNTS: [&str; 2] = ["/snap", "/var/lib/snapd/snap"];

/// The command snapd starts the srelens snap with, when `exe` runs from it.
///
/// That path outlives a refresh; the executable's own names a revision, which
/// snapd deletes a few updates later. The path decides rather than `$SNAP`:
/// a classic snap passes its variables on to everything it starts.
pub(crate) fn launcher(exe: &Path) -> Option<PathBuf> {
    MOUNTS
        .map(Path::new)
        .into_iter()
        .find(|mount| exe.starts_with(mount.join("srelens")))
        .map(|mount| mount.join("bin/srelens"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snap_is_started_through_snapd_not_its_numbered_revision() {
        // Ubuntu mounts snaps on /snap, Fedora and Arch on /var/lib/snapd/snap.
        // The revision in the path is deleted a few updates later.
        assert_eq!(
            launcher(Path::new("/snap/srelens/12/usr/bin/srelens")),
            Some(PathBuf::from("/snap/bin/srelens"))
        );
        assert_eq!(
            launcher(Path::new("/var/lib/snapd/snap/srelens/12/usr/bin/srelens")),
            Some(PathBuf::from("/var/lib/snapd/snap/bin/srelens"))
        );
    }

    #[test]
    fn a_copy_that_is_not_the_snap_has_no_snap_launcher() {
        // A deb started from another snap's terminal inherits that snap's
        // SNAP variables, so the path decides, not the environment.
        for exe in [
            "/usr/bin/srelens",
            "/snap/code/200/srelens",
            "/snap/srelens-fork/1/usr/bin/srelens",
            "/home/me/snap/srelens/1/srelens",
        ] {
            assert_eq!(launcher(Path::new(exe)), None, "{exe}");
        }
    }
}
