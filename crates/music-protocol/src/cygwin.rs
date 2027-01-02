//! What Windows does differently underneath Cygwin, put right in one place.

use std::{
    ffi::{c_char, c_int},
    time::Duration,
};

unsafe extern "C" {
    fn fdatasync(fd: c_int) -> c_int;
    fn _get_osfhandle(fd: c_int) -> isize;
}

const ERROR_ACCESS_DENIED: u32 = 5;
#[link(name = "kernel32")]
unsafe extern "system" {
    fn ReOpenFile(file: isize, access: u32, share: u32, flags: u32) -> isize;
    fn FlushFileBuffers(file: isize) -> c_int;
    fn CloseHandle(file: isize) -> c_int;
    fn GetLastError() -> u32;
}

/// Repeat `call` while Windows says that somebody has the file open.
///
/// A virus scanner or the search index opens a new file for a moment, and
/// until it is done nothing around that file can be moved: a journal that had
/// just been written could not be put in its place. A call that is refused for
/// good fails as before, about three seconds later.
pub fn patiently(mut call: impl FnMut() -> c_int) -> c_int {
    let mut wait = Duration::from_millis(25);
    for _ in 0..8 {
        let result = call();
        if result == 0
            || !matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EACCES | libc::EBUSY | libc::EPERM)
            )
        {
            return result;
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(800));
    }
    call()
}

/// `std::fs::rename` ends up here, and then in Cygwin's `renameat`.
///
/// # Safety
/// As for the C function: both are strings that end in a NUL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    patiently(|| unsafe { libc::renameat(libc::AT_FDCWD, from, libc::AT_FDCWD, to) })
}

/// `File::sync_all` ends up here instead of in Cygwin's own `fsync`.
///
/// Windows flushes a file only through a handle that may write, so syncing a
/// file that was opened for reading fails with EACCES, which Linux allows and
/// this program does in many places: the first dry run on Windows stopped on
/// it. Windows then gives a second handle on the same file, which may write.
/// Not a second descriptor: closing one drops every lock this process has on
/// the file, SQLite's included. Cygwin's `fdatasync` is its `fsync` under
/// another name.
///
/// # Safety
/// As for the C function: any number is allowed, a closed one gives EBADF.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fsync(fd: c_int) -> c_int {
    let result = unsafe { fdatasync(fd) };
    if result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EACCES) {
        return result;
    }
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const SHARE_ALL: u32 = 7;
    unsafe {
        let again = ReOpenFile(_get_osfhandle(fd), GENERIC_WRITE, SHARE_ALL, 0);
        if again == -1 {
            // Nobody may write this file, so there is nothing of ours to
            // flush. Whoever wrote it flushed it then.
            return if GetLastError() == ERROR_ACCESS_DENIED {
                0
            } else {
                result
            };
        }
        let flushed = FlushFileBuffers(again);
        CloseHandle(again);
        if flushed != 0 {
            0
        } else {
            *libc::__errno() = libc::EIO;
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Write, os::unix::fs::PermissionsExt};

    #[test]
    fn a_file_opened_for_reading_can_be_synced() {
        let path = std::env::temp_dir().join(format!("sync-read-only-{}", std::process::id()));
        fs::File::create(&path).unwrap().write_all(b"x").unwrap();
        fs::File::open(&path).unwrap().sync_all().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        fs::File::open(&path).unwrap().sync_all().unwrap();
        fs::File::open(path.parent().unwrap())
            .unwrap()
            .sync_all()
            .unwrap();
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn syncing_keeps_the_locks_of_this_process() {
        use std::os::fd::AsRawFd;
        let path = std::env::temp_dir().join(format!("sync-locks-{}", std::process::id()));
        let file = fs::File::create(&path).unwrap();
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        lock.l_len = 1;
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock) },
            0
        );
        let reader = fs::File::open(&path).unwrap();
        reader.sync_all().unwrap();
        // Only another process sees a lock, so a child looks.
        let child = unsafe { libc::fork() };
        if child == 0 {
            unsafe {
                let locked = libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) == 0
                    && lock.l_type != libc::F_UNLCK as libc::c_short;
                libc::_exit(i32::from(!locked));
            }
        }
        let mut status = -1;
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        assert_eq!(status, 0, "the lock is gone");
        drop(reader);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_folder_somebody_looks_into_for_a_moment_is_moved_after_that() {
        let base = std::env::temp_dir().join(format!("rename-busy-{}", std::process::id()));
        fs::create_dir_all(base.join("from")).unwrap();
        let held = fs::File::create(base.join("from/file")).unwrap();
        let scanner = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            drop(held);
        });
        fs::rename(base.join("from"), base.join("to")).unwrap();
        scanner.join().unwrap();
        assert!(base.join("to/file").is_file());
        // What isn't there is said at once.
        let now = std::time::Instant::now();
        assert!(fs::rename(base.join("absent"), base.join("x")).is_err());
        assert!(now.elapsed().as_millis() < 20);
        fs::remove_dir_all(&base).unwrap();
    }
}
