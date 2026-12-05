use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::io::FromRawHandle;
use std::path::Path;

use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetFileInformationByHandle, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    OPEN_ALWAYS, OPEN_EXISTING, RemoveDirectoryW,
};

use crate::win::{pcwstr, wide};

pub fn read_text(path: &Path) -> Option<String> {
    let path_wide = wide(&path.to_string_lossy());
    let handle = unsafe {
        CreateFileW(
            pcwstr(&path_wide),
            GENERIC_READ.0,
            FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(handle, &mut info) }.is_err()
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    {
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        return None;
    }
    let mut file = unsafe { File::from_raw_handle(handle.0) };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

pub fn open_verified(path: &Path, truncate: bool, share: FILE_SHARE_MODE) -> Option<File> {
    let path_wide = wide(&path.to_string_lossy());
    for _ in 0..3 {
        let handle = unsafe {
            CreateFileW(
                pcwstr(&path_wide),
                GENERIC_WRITE.0 | FILE_READ_ATTRIBUTES.0,
                share,
                None,
                OPEN_ALWAYS,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        };
        let handle = match handle {
            Ok(handle) => handle,
            Err(_) => {
                if crate::win::last_error() == 4390 && delete_reparse(path) {
                    continue;
                }
                return None;
            }
        };

        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(handle, &mut info) }.is_err() {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
            return None;
        }

        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
            if !delete_reparse(path) {
                return None;
            }
            continue;
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
            return None;
        }

        let mut file = unsafe { File::from_raw_handle(handle.0) };
        let result = if truncate {
            file.set_len(0)
                .and_then(|_| file.seek(SeekFrom::Start(0)).map(|_| ()))
        } else {
            file.seek(SeekFrom::End(0)).map(|_| ())
        };
        return result.ok().map(|_| file);
    }
    None
}

fn delete_reparse(path: &Path) -> bool {
    if std::fs::remove_file(path).is_ok() {
        return true;
    }
    let path_wide = wide(&path.to_string_lossy());
    unsafe { RemoveDirectoryW(pcwstr(&path_wide)).is_ok() }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        "{}.{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings"),
        std::process::id(),
        stamp
    ));

    if write_file(&tmp, bytes) {
        let tmp_wide = wide(&tmp.to_string_lossy());
        let dest_wide = wide(&path.to_string_lossy());
        if unsafe {
            MoveFileExW(
                pcwstr(&tmp_wide),
                pcwstr(&dest_wide),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .is_ok()
        {
            return true;
        }
    }

    let _ = std::fs::remove_file(&tmp);
    write_file(path, bytes)
}

fn write_file(path: &Path, bytes: &[u8]) -> bool {
    let Some(mut file) = open_verified(path, true, FILE_SHARE_MODE(0)) else {
        return false;
    };
    file.write_all(bytes).is_ok() && file.sync_all().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_regular_text_files() {
        let dir = std::env::temp_dir().join(format!("tt-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{\"schema\":1}").unwrap();
        assert_eq!(read_text(&path).as_deref(), Some("{\"schema\":1}"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_replaces_the_destination_and_removes_the_tmp() {
        let dir = std::env::temp_dir().join(format!("tt-safe-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, b"old").unwrap();

        assert!(write_atomic(&path, b"new"));
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
