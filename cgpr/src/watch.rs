//! fanotify filesystem watcher (FAN_MARK_FILESYSTEM + FAN_REPORT_DFID_NAME): one fd for the whole dataset,
//! zero scanning. Needs CAP_SYS_ADMIN and CAP_DAC_READ_SEARCH; callers degrade to the safety-net timer without it.
use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};
use rustix::thread::{CapabilitySet, CapabilitySets};

use crate::sys;

const FAN_CLOEXEC: u32 = 1;
const FAN_NONBLOCK: u32 = 2;
const FAN_UNLIMITED_QUEUE: u32 = 0x10;
const FAN_REPORT_DFID_NAME: u32 = 0xc00;
const FAN_MARK_ADD: u32 = 1;
const FAN_MARK_FILESYSTEM: u32 = 0x100;
const MASK: u64 = 0x4 /*ATTRIB*/ | 0x8 /*CLOSE_WRITE*/ | 0x40 | 0x80 /*MOVED*/ | 0x100 | 0x200 /*CREATE,DELETE*/ | 0x4000_0000 /*ONDIR*/;
const FAN_Q_OVERFLOW: u64 = 0x4000;
const FAN_ONDIR: u64 = 0x4000_0000;
const INFO_DFID_NAME: u8 = 2;

pub struct Watcher {
    group: OwnedFd,
    mounts: HashMap<[u8; 8], OwnedFd>,
    cache: HashMap<Vec<u8>, PathBuf>,
    root: PathBuf,
    ignore: Vec<String>,
    depth: usize,
}

pub struct Events {
    pub paths: Vec<PathBuf>,
    pub overflow: bool,
}

/// Mount points strictly below `root` (nested datasets/filesystems need their own fanotify marks), except those at or below a
/// skipped rel prefix (`worktrees/`: their events could never map to a synced repo, and builds there are busy).
pub fn nested_mounts(mountinfo: &str, root: &Path, skip: &[String]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for l in mountinfo.lines() {
        let Some(mp) = l.split(' ').nth(4) else {
            continue;
        };
        let p = PathBuf::from(unescape(mp));
        if p == root || !p.starts_with(root) {
            continue;
        }
        let rel = format!("{}/", p.strip_prefix(root).unwrap_or(&p).to_string_lossy());
        if skip.iter().any(|s| rel.starts_with(s.as_str())) {
            continue;
        }
        // ZFS snapshot automounts (<dataset>/.zfs/snapshot/<name>): read-only, never a repo, and a mark holds the
        // snapshot open, so `zfs destroy` of it fails with "dataset is busy" for as long as the daemon runs.
        if rel.contains("/.zfs/") || rel.starts_with(".zfs/") {
            continue;
        }
        v.push(p);
    }
    v.sort();
    v.dedup();
    v
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push(u8::from_str_radix(&s[i + 1..i + 4], 8).unwrap_or(b'?'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// The filesystem id as the bytes of the kernel's `__kernel_fsid_t`, which is how an event carries it.
fn fsid_of(path: &Path) -> Option<[u8; 8]> {
    // statvfs gives the kernel's two 32-bit words as one number, the first one in the low half.
    let both = rustix::fs::statvfs(path).ok()?.f_fsid;
    let mut id = [0u8; 8];
    id[..4].copy_from_slice(&(both as u32).to_ne_bytes());
    id[4..].copy_from_slice(&((both >> 32) as u32).to_ne_bytes());
    Some(id)
}

impl Watcher {
    /// Marks the filesystem of `root` and every filesystem mounted below it. Returns warnings for nested marks that failed.
    pub fn new(
        root: &Path,
        ignore: Vec<String>,
        depth: usize,
        skip: &[String],
    ) -> Result<(Watcher, Vec<String>), String> {
        // Unlimited queue (needs CAP_SYS_ADMIN at init): build floods must not overflow into full passes.
        let flags = FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_DFID_NAME;
        let group = sys::fanotify_init(flags | FAN_UNLIMITED_QUEUE)
            .or_else(|_| sys::fanotify_init(flags))
            .map_err(|e| format!("fanotify_init: {e}"))?;
        let mut w = Watcher {
            group,
            mounts: HashMap::new(),
            cache: HashMap::new(),
            root: root.to_path_buf(),
            ignore,
            depth,
        };
        let mut warns = vec![];
        let mut paths = vec![root.to_path_buf()];
        paths.extend(nested_mounts(
            &std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default(),
            root,
            skip,
        ));
        for (i, p) in paths.iter().enumerate() {
            match w.mark(p) {
                Ok(()) => {}
                Err(e) if i == 0 => return Err(e),
                Err(e) => warns.push(format!("nested mount {}: {e}", p.display())),
            }
        }
        Ok((w, warns))
    }

    fn mark(&mut self, p: &Path) -> Result<(), String> {
        sys::fanotify_mark(
            self.group.as_fd(),
            FAN_MARK_ADD | FAN_MARK_FILESYSTEM,
            MASK,
            p,
        )
        .map_err(|e| format!("fanotify_mark: {e}"))?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mount = rustix::fs::open(p, flags, Mode::empty())
            .map_err(|e| format!("open: {}", std::io::Error::from(e)))?;
        let id = fsid_of(p).ok_or("statfs failed")?;
        self.mounts.insert(id, mount);
        Ok(())
    }

    fn resolve(&mut self, fsid: [u8; 8], handle: &[u8]) -> Option<PathBuf> {
        let mut key = fsid.to_vec();
        key.extend_from_slice(handle);
        if let Some(p) = self.cache.get(&key) {
            return Some(p.clone());
        }
        let mount = self.mounts.get(&fsid)?;
        // struct file_handle {u32 bytes; i32 type; u8 f_handle[]}
        let dir = sys::open_directory_by_handle(mount.as_fd(), handle).ok()?;
        let fd = std::os::fd::AsRawFd::as_raw_fd(&dir);
        let p = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
        drop(dir);
        if let Some(p) = &p {
            if self.cache.len() > 50_000 {
                self.cache.clear();
            }
            self.cache.insert(key, p.clone());
        }
        p
    }

    /// Drain pending events; returns the paths (dir + name) that fall under the root.
    pub fn read(&mut self) -> Events {
        let mut ev = Events {
            paths: vec![],
            overflow: false,
        };
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match rustix::io::read(&self.group, &mut buf[..]) {
                Ok(n) if n > 0 => n,
                _ => break,
            };
            let b = &buf[..n];
            let mut off = 0;
            while off + 24 <= b.len() {
                let len = u32::from_ne_bytes(b[off..off + 4].try_into().unwrap()) as usize;
                let mlen = u16::from_ne_bytes(b[off + 6..off + 8].try_into().unwrap()) as usize;
                let mask = u64::from_ne_bytes(b[off + 8..off + 16].try_into().unwrap());
                if len < 24 || off + len > b.len() {
                    break;
                }
                if mask & FAN_Q_OVERFLOW != 0 {
                    ev.overflow = true;
                }
                let mut io = off + mlen;
                while io + 4 <= off + len {
                    let ty = b[io];
                    let il = u16::from_ne_bytes(b[io + 2..io + 4].try_into().unwrap()) as usize;
                    if il < 4 || io + il > off + len {
                        break;
                    }
                    if ty == INFO_DFID_NAME && il >= 4 + 8 + 8 {
                        let fh = io + 12; // after header(4) + fsid(8)
                        let hb = u32::from_ne_bytes(b[fh..fh + 4].try_into().unwrap()) as usize;
                        let hend = fh + 8 + hb;
                        if hend <= io + il {
                            let handle = &b[fh..hend];
                            let fsid: [u8; 8] = b[io + 4..io + 12].try_into().unwrap();
                            let name_bytes = &b[hend..io + il];
                            let name = name_bytes.split(|c| *c == 0).next().unwrap_or(&[]);
                            let is_dir_event = mask & FAN_ONDIR != 0;
                            if let Some(mut p) = self.resolve(fsid, handle) {
                                if !name.is_empty() && name != b"." {
                                    p.push(std::ffi::OsStr::from_bytes(name));
                                }
                                if is_dir_event && mask & (0x40 | 0x200) != 0 {
                                    self.cache.clear();
                                } // dir moved/removed: cached paths stale
                                if p.starts_with(&self.root) {
                                    ev.paths.push(p);
                                }
                            }
                        }
                    }
                    io += il;
                }
                off += len;
            }
        }
        ev
    }

    /// Map an event path to a repo (its first `depth` components) if it is a relevant change.
    pub fn repo_of(&self, p: &Path) -> Option<String> {
        repo_of(&self.root, self.depth, &self.ignore, p)
    }
}

/// The repo (first `depth` components below root) an event path belongs to, if it is a relevant change.
pub fn repo_of(root: &Path, depth: usize, ignore: &[String], p: &Path) -> Option<String> {
    let rest = p.strip_prefix(root).ok()?;
    let comps: Vec<&str> = rest
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if comps.len() <= depth {
        return None;
    }
    let tail = &comps[depth..];
    if tail[0] == ".git" {
        let keep = matches!(tail.get(1), Some(&"HEAD") | Some(&"packed-refs"))
            || (tail.get(1) == Some(&"refs") && tail.get(2) != Some(&"sync"));
        if !keep || tail.last().is_some_and(|l| l.ends_with(".lock")) {
            return None;
        }
    } else if tail.iter().any(|c| ignore.iter().any(|i| i == c)) {
        return None;
    }
    Some(comps[..depth].join("/"))
}

impl AsFd for Watcher {
    /// The event queue, to wait on.
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.group.as_fd()
    }
}

/// After the marks exist, nothing needs CAP_SYS_ADMIN any more and git/ssh children must not inherit anything:
/// clear the ambient set and keep only CAP_DAC_READ_SEARCH (for open_by_handle_at) when a watcher runs.
pub fn drop_caps(keep_dac_read_search: bool) {
    let _ = rustix::thread::clear_ambient_capability_set();
    let keep = if keep_dac_read_search {
        CapabilitySet::DAC_READ_SEARCH
    } else {
        CapabilitySet::empty()
    };
    // Where the one to keep is not held, asking for it is refused: then nothing is kept.
    for kept in [keep, CapabilitySet::empty()] {
        let sets = CapabilitySets {
            effective: kept,
            permitted: kept,
            inheritable: CapabilitySet::empty(),
        };
        if rustix::thread::set_capabilities(None, sets).is_ok() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_mounts_below_root_only() {
        let mi = "30 1 0:25 / /data/work rw - zfs a rw\n31 30 0:26 / /data/work/projects rw - zfs b rw\n32 31 0:27 / /data/work/projects/forge/with\\040space rw - ext4 c rw\n33 1 0:28 / /other rw - ext4 d rw\n";
        let root = Path::new("/data/work/projects");
        assert_eq!(
            nested_mounts(mi, root, &[]),
            vec![PathBuf::from("/data/work/projects/forge/with space")]
        );
    }
    #[test]
    fn nested_mounts_under_skipped_prefixes_get_no_mark() {
        let mi = "31 1 0:26 / /p rw - zfs b rw\n32 31 0:27 / /p/forge rw - zfs c rw\n33 31 0:28 / /p/worktrees rw - zfs d rw\n34 31 0:29 / /p/sandbox rw - zfs e rw\n";
        let skip = vec!["worktrees/".to_string(), "sandbox/".to_string()];
        assert_eq!(
            nested_mounts(mi, Path::new("/p"), &skip),
            vec![PathBuf::from("/p/forge")]
        );
    }
    #[test]
    fn zfs_snapshot_automounts_get_no_mark() {
        let mi = "31 1 0:26 / /p rw - zfs b rw\n32 31 0:27 / /p/github rw - zfs c rw\n33 32 0:28 / /p/github/.zfs/snapshot/s1 ro - zfs c@s1 ro\n34 31 0:29 / /p/.zfs/snapshot/s2 ro - zfs b@s2 ro\n";
        assert_eq!(
            nested_mounts(mi, Path::new("/p"), &[]),
            vec![PathBuf::from("/p/github")]
        );
    }
    #[test]
    fn repo_of_follows_depth() {
        let ign = vec!["target".to_string()];
        let root = Path::new("/p");
        assert_eq!(
            repo_of(root, 2, &ign, Path::new("/p/org/repo/src/lib.rs")).as_deref(),
            Some("org/repo")
        );
        assert_eq!(
            repo_of(root, 3, &ign, Path::new("/p/forge/org/repo/src/lib.rs")).as_deref(),
            Some("forge/org/repo")
        );
        assert_eq!(repo_of(root, 3, &ign, Path::new("/p/forge/org/repo")), None);
        assert_eq!(
            repo_of(root, 3, &ign, Path::new("/p/forge/org/repo/target/x")),
            None
        );
        assert_eq!(
            repo_of(root, 3, &ign, Path::new("/p/forge/org/repo/.git/HEAD")).as_deref(),
            Some("forge/org/repo")
        );
        assert_eq!(
            repo_of(
                root,
                3,
                &ign,
                Path::new("/p/forge/org/repo/.git/objects/ab/cd")
            ),
            None
        );
    }
    #[test]
    fn dropping_caps_leaves_children_nothing() {
        drop_caps(false);
        let st = std::fs::read_to_string("/proc/self/status").unwrap();
        let eff = st.lines().find(|l| l.starts_with("CapEff:")).unwrap();
        assert!(eff.ends_with("0000000000000000"), "{eff}");
    }
}
