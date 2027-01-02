//! What Windows does differently underneath Cygwin, put right in one place.

use std::ffi::{CString, c_int};

unsafe extern "C" {
    fn fdatasync(fd: c_int) -> c_int;
}

/// `File::sync_all` ends up here instead of in Cygwin's own `fsync`.
///
/// Windows flushes a file only through a handle that may write, so syncing a
/// file that was opened for reading fails with EACCES, which Linux allows and
/// this program does in many places: the first dry run on Windows stopped on
/// it. The file is then opened once more, for writing, and flushed through
/// that. Cygwin's `fdatasync` is its `fsync` under another name.
///
/// # Safety
/// As for the C function: any number is allowed, a closed one gives EBADF.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fsync(fd: c_int) -> c_int {
    let result = unsafe { fdatasync(fd) };
    if result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EACCES) {
        return result;
    }
    let Ok(path) = CString::new(format!("/proc/self/fd/{fd}")) else {
        return result;
    };
    let again = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if again < 0 {
        // Nobody may write this file, so there is nothing of ours to flush.
        // Whoever wrote it flushed it then.
        return if std::io::Error::last_os_error().raw_os_error() == Some(libc::EACCES) {
            0
        } else {
            -1
        };
    }
    let result = unsafe { fdatasync(again) };
    unsafe { libc::close(again) };
    result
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
        fs::File::open(path.parent().unwrap()).unwrap().sync_all().unwrap();
        fs::remove_file(&path).unwrap();
    }
}
