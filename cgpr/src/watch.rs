//! fanotify filesystem watcher (FAN_MARK_FILESYSTEM + FAN_REPORT_DFID_NAME): one fd for the whole dataset,
//! zero scanning. Needs CAP_SYS_ADMIN and CAP_DAC_READ_SEARCH; callers degrade to the safety-net timer without it.
use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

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
    pub fd: RawFd,
    mounts: HashMap<[u8; 8], RawFd>,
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

fn fsid_of(path: &Path) -> Option<[u8; 8]> {
    let c = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let v: [i32; 2] = unsafe { std::mem::transmute_copy(&st.f_fsid) };
    let mut o = [0u8; 8];
    o[..4].copy_from_slice(&v[0].to_ne_bytes());
    o[4..].copy_from_slice(&v[1].to_ne_bytes());
    Some(o)
}

impl Watcher {
    /// Marks the filesystem of `root` and every filesystem mounted below it. Returns warnings for nested marks that failed.
    pub fn new(
        root: &Path,
        ignore: Vec<String>,
        depth: usize,
        skip: &[String],
    ) -> Result<(Watcher, Vec<String>), String> {
        let init = |flags: u32| unsafe {
            libc::syscall(
                libc::SYS_fanotify_init,
                flags,
                libc::O_RDONLY | libc::O_CLOEXEC,
            )
        };
        // Unlimited queue (needs CAP_SYS_ADMIN at init): build floods must not overflow into full passes.
        let mut fd = init(FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_DFID_NAME | FAN_UNLIMITED_QUEUE);
        if fd < 0 {
            fd = init(FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_DFID_NAME);
        }
        if fd < 0 {
            return Err(format!(
                "fanotify_init: {}",
                std::io::Error::last_os_error()
            ));
        }
        let fd = fd as RawFd;
        let mut w = Watcher {
            fd,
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
        let c = CString::new(p.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        let r = unsafe {
            libc::syscall(
                libc::SYS_fanotify_mark,
                self.fd,
                FAN_MARK_ADD | FAN_MARK_FILESYSTEM,
                MASK,
                libc::AT_FDCWD,
                c.as_ptr(),
            )
        };
        if r < 0 {
            return Err(format!(
                "fanotify_mark: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mfd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if mfd < 0 {
            return Err(format!("open: {}", std::io::Error::last_os_error()));
        }
        match fsid_of(p) {
            Some(id) => {
                self.mounts.insert(id, mfd);
                Ok(())
            }
            None => {
                unsafe { libc::close(mfd) };
                Err("statfs failed".into())
            }
        }
    }

    fn resolve(&mut self, fsid: [u8; 8], handle: &[u8]) -> Option<PathBuf> {
        let mut key = fsid.to_vec();
        key.extend_from_slice(handle);
        if let Some(p) = self.cache.get(&key) {
            return Some(p.clone());
        }
        let mount_fd = *self.mounts.get(&fsid)?;
        let mut buf = handle.to_vec(); // struct file_handle {u32 bytes; i32 type; u8 f_handle[]}
        let fd = unsafe {
            libc::syscall(
                libc::SYS_open_by_handle_at,
                mount_fd,
                buf.as_mut_ptr(),
                libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        let p = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
        unsafe { libc::close(fd as i32) };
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
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut _, buf.len()) };
            if n <= 0 {
                break;
            }
            let b = &buf[..n as usize];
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

impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
            for fd in self.mounts.values() {
                libc::close(*fd);
            }
        }
    }
}

/// After the marks exist, nothing needs CAP_SYS_ADMIN any more and git/ssh children must not inherit anything:
/// clear the ambient set and keep only CAP_DAC_READ_SEARCH (for open_by_handle_at) when a watcher runs.
pub fn drop_caps(keep_dac_read_search: bool) {
    const PR_CAP_AMBIENT: i32 = 47;
    const PR_CAP_AMBIENT_CLEAR_ALL: u64 = 4;
    #[repr(C)]
    struct Hdr {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    unsafe {
        libc::prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0);
    }
    let hdr = Hdr {
        version: 0x2008_0522,
        pid: 0,
    };
    let keep: u32 = if keep_dac_read_search { 1 << 2 } else { 0 };
    for k in [keep, 0] {
        let d = [
            Data {
                effective: k,
                permitted: k,
                inheritable: 0,
            },
            Data {
                effective: 0,
                permitted: 0,
                inheritable: 0,
            },
        ];
        if unsafe { libc::syscall(libc::SYS_capset, &hdr, d.as_ptr()) } == 0 {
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
