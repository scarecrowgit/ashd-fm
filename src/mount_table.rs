//! The mount table as the sidebar's "devices" section needs it: `/proc/self/mountinfo`
//! parsed into entries, and the rule that picks one mount point per device.
//!
//! Pure std on purpose, so the parsing and the choice can be tested without the UI.

use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

/// One line of `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    /// Source as written in the table (`/dev/nvme0n1p2`, `tmpfs`, ...).
    pub device: String,
    /// Where it is mounted.
    pub mount: PathBuf,
    /// Directory of the filesystem that appears at `mount`: `/` for a whole filesystem,
    /// `/tmp` for a bind mount of its `tmp` directory, `/@home` for a btrfs subvolume.
    pub root: PathBuf,
    pub fstype: String,
}

impl MountEntry {
    /// The whole filesystem is mounted here, not one of its directories.
    pub fn is_fs_root(&self) -> bool {
        self.root.as_os_str() == "/"
    }
}

/// Parses `/proc/self/mountinfo`. Lines that do not have the documented shape are skipped.
///
/// Format (proc(5)): `id parent major:minor root mount options [optional...] - fstype source super-options`.
pub fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<MountEntry> {
    let (left, right) = line.split_once(" - ")?;
    let mut left = left.split(' ');
    let (_id, _parent, _dev) = (left.next()?, left.next()?, left.next()?);
    let root = left.next()?;
    let mount = left.next()?;
    let mut right = right.split(' ');
    let fstype = right.next()?;
    let device = right.next()?;
    Some(MountEntry {
        device: String::from_utf8_lossy(&unescape_octal(device)).into_owned(),
        mount: PathBuf::from(OsString::from_vec(unescape_octal(mount))),
        root: PathBuf::from(OsString::from_vec(unescape_octal(root))),
        fstype: fstype.to_string(),
    })
}

/// Decodes the `\040`-style octal escapes of the kernel's mount tables.
pub fn unescape_octal(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
            out.push(v as u8);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// Whether `candidate` should stand for its device in place of `current`, when several
/// mounts share one device (bind mounts, btrfs subvolumes).
///
/// The mount of the whole filesystem wins over binds of its directories: a disk bound into
/// `/tmp` and `/home/user` is still listed at `/mnt/storage`. Between equals, the shorter
/// mount point wins (`/` before `/home` for btrfs subvolumes).
pub fn represents_better(candidate: &MountEntry, current: &MountEntry) -> bool {
    let key = |m: &MountEntry| (!m.is_fs_root(), m.mount.as_os_str().len());
    key(candidate) < key(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
22 1 8:19 / / rw,relatime shared:1 - ext4 /dev/sdb3 rw
40 22 259:2 / /mnt/storage rw,relatime shared:30 - ext4 /dev/nvme0n1p2 rw
41 22 259:2 /tmp /tmp rw,relatime shared:30 - ext4 /dev/nvme0n1p2 rw
42 22 259:2 /home/vxwwx /home/vxwwx rw,relatime shared:30 - ext4 /dev/nvme0n1p2 rw
43 22 8:3 / /mnt/my\\040disk rw,relatime - ext4 /dev/sda3 rw
44 22 0:5 / /dev rw,nosuid master:2 - devtmpfs devtmpfs rw,size=4k
not a mountinfo line
";

    #[test]
    fn parses_fields_and_escapes() {
        let t = parse_mountinfo(TABLE);
        assert_eq!(t.len(), 6, "the malformed line is skipped");
        assert_eq!(t[1].device, "/dev/nvme0n1p2");
        assert_eq!(t[1].mount, PathBuf::from("/mnt/storage"));
        assert!(t[1].is_fs_root());
        assert_eq!(t[2].root, PathBuf::from("/tmp"));
        assert!(!t[2].is_fs_root());
        assert_eq!(t[4].mount, PathBuf::from("/mnt/my disk"));
        assert_eq!(t[5].fstype, "devtmpfs");
    }

    #[test]
    fn optional_fields_are_allowed() {
        let t = parse_mountinfo("1 0 8:1 / /a rw shared:1 master:2 propagate_from:3 - xfs /dev/sda1 rw\n");
        assert_eq!(t[0].fstype, "xfs");
        assert_eq!(t[0].device, "/dev/sda1");
    }

    /// Mirrors how the sidebar keeps one mount per device.
    fn shown_per_device(t: &[MountEntry]) -> Vec<PathBuf> {
        let mut best: Vec<&MountEntry> = Vec::new();
        for m in t {
            match best.iter_mut().find(|b| b.device == m.device) {
                Some(b) if represents_better(m, b) => *b = m,
                Some(_) => {}
                None => best.push(m),
            }
        }
        best.iter().map(|m| m.mount.clone()).collect()
    }

    #[test]
    fn whole_filesystem_beats_shorter_bind_mounts() {
        let t = parse_mountinfo(TABLE);
        let shown = shown_per_device(&t);
        assert!(shown.contains(&PathBuf::from("/mnt/storage")), "{shown:?}");
        assert!(!shown.contains(&PathBuf::from("/tmp")), "{shown:?}");
        assert!(!shown.contains(&PathBuf::from("/home/vxwwx")), "{shown:?}");
    }

    #[test]
    fn same_when_the_bind_comes_first() {
        let t: Vec<_> = parse_mountinfo(TABLE).into_iter().rev().collect();
        assert!(shown_per_device(&t).contains(&PathBuf::from("/mnt/storage")));
    }

    #[test]
    fn btrfs_subvolumes_keep_the_shortest_mount() {
        let t = parse_mountinfo(
            "1 0 0:30 /@home /home rw - btrfs /dev/sda2 rw\n2 0 0:30 /@ / rw - btrfs /dev/sda2 rw\n",
        );
        assert_eq!(shown_per_device(&t), vec![PathBuf::from("/")]);
    }
}
