//! The three system calls of the watcher that neither std nor rustix offers: fanotify_init, fanotify_mark and
//! open_by_handle_at. This is the only `unsafe` of the crate; each wrapper takes and returns owned or checked values,
//! and everything else (reading, polling, statfs, capabilities) goes through rustix.
#![allow(unsafe_code)]

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Bytes of `struct file_handle` before its handle: `u32 handle_bytes`, `i32 handle_type`.
const HANDLE_HEADER: usize = 8;

fn owned(fd: libc::c_long) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the system call just returned this descriptor, and nothing else holds it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

pub fn fanotify_init(flags: u32) -> io::Result<OwnedFd> {
    // SAFETY: both arguments are integers.
    owned(unsafe {
        libc::syscall(
            libc::SYS_fanotify_init,
            flags,
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    })
}

pub fn fanotify_mark(group: BorrowedFd<'_>, flags: u32, mask: u64, path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `group` is open and `path` is NUL-terminated and outlives the call.
    let answer = unsafe {
        libc::syscall(
            libc::SYS_fanotify_mark,
            group.as_raw_fd(),
            flags,
            mask,
            libc::AT_FDCWD,
            path.as_ptr(),
        )
    };
    if answer < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Opens the directory `handle` (a whole `struct file_handle`) names, as an `O_PATH` descriptor.
pub fn open_directory_by_handle(mount: BorrowedFd<'_>, handle: &[u8]) -> io::Result<OwnedFd> {
    // The kernel reads as many bytes as the header says: a shorter buffer is refused here.
    let declared = handle
        .get(..4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_ne_bytes);
    if declared.is_none_or(|bytes| handle.len() < HANDLE_HEADER + bytes as usize) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut handle = handle.to_vec();
    // SAFETY: `mount` is open and the buffer holds the header and all the bytes it declares.
    owned(unsafe {
        libc::syscall(
            libc::SYS_open_by_handle_at,
            mount.as_raw_fd(),
            handle.as_mut_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn a_handle_shorter_than_it_says_never_reaches_the_kernel() {
        let here = std::fs::File::open(".").expect("open");
        let mut handle = 64u32.to_ne_bytes().to_vec();
        handle.extend_from_slice(&[0; 8]);
        for bad in [&handle[..], &handle[..2]] {
            let refused = open_directory_by_handle(here.as_fd(), bad).expect_err("refused");
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        }
    }
}
