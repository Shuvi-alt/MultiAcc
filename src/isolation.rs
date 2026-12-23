use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

const ROBLOX_EXE_NAME: &str = "robloxplayerbeta.exe";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupOutcome {
    Cleaned {
        files_removed: usize,
        dirs_removed: usize,
    },
    SkippedRobloxRunning {
        running_count: usize,
    },
}

struct SnapshotHandle(HANDLE);

impl Drop for SnapshotHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid ToolHelp snapshot handle owned exclusively by this guard.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn count_running_roblox_processes() -> Result<usize, String> {
    // SAFETY: `TH32CS_SNAPPROCESS` with pid 0 enumerates process metadata only (no memory access).
    let raw_handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(|err| format!("Failed to snapshot running processes: {err}"))?;
    let snapshot = SnapshotHandle(raw_handle);

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    // SAFETY: `snapshot.0` is a valid snapshot handle and `entry.dwSize` is initialized.
    if unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_err() {
        return Ok(0);
    }

    let mut count = 0usize;
    loop {
        if exe_name_matches_roblox(&entry.szExeFile) {
            count = count.saturating_add(1);
        }

        // SAFETY: `snapshot.0` is valid and `entry` has its initialized `dwSize`.
        if unsafe { Process32NextW(snapshot.0, &mut entry) }.is_err() {
            break;
        }
    }

    Ok(count)
}

pub fn cleanup_targets() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
        let roblox = PathBuf::from(local_appdata).join("Roblox");
        candidates.push(roblox.join("logs"));
        candidates.push(roblox.join("LocalStorage"));
        candidates.push(roblox.join("http"));
    }

    let temp_roblox = std::env::temp_dir().join("Roblox");
    candidates.push(temp_roblox.join("http"));
    candidates.push(temp_roblox);

    candidates.into_iter().filter(|p| p.is_dir()).collect()
}

pub fn clean_if_idle() -> Result<CleanupOutcome, String> {
    let running_count = count_running_roblox_processes()?;
    if running_count > 0 {
        return Ok(CleanupOutcome::SkippedRobloxRunning { running_count });
    }

    let mut files_removed = 0usize;
    let mut dirs_removed = 0usize;

    for target in cleanup_targets() {
        let (files, dirs) = clean_directory_contents(&target);
        files_removed = files_removed.saturating_add(files);
        dirs_removed = dirs_removed.saturating_add(dirs);
    }

    Ok(CleanupOutcome::Cleaned {
        files_removed,
        dirs_removed,
    })
}

fn clean_directory_contents(dir: &Path) -> (usize, usize) {
    if !dir.is_dir() {
        return (0, 0);
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };

    let mut files_removed = 0usize;
    let mut dirs_removed = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            let (nested_files, nested_dirs) = clean_directory_contents(&path);
            files_removed = files_removed.saturating_add(nested_files);
            dirs_removed = dirs_removed.saturating_add(nested_dirs);
            if fs::remove_dir(&path).is_ok() {
                dirs_removed = dirs_removed.saturating_add(1);
            }
        } else if fs::remove_file(&path).is_ok() {
            files_removed = files_removed.saturating_add(1);
        }
    }

    (files_removed, dirs_removed)
}

fn exe_name_matches_roblox(wide_buf: &[u16]) -> bool {
    let len = wide_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(wide_buf.len());
    let name = String::from_utf16_lossy(&wide_buf[..len]);
    name.eq_ignore_ascii_case(ROBLOX_EXE_NAME)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{clean_directory_contents, exe_name_matches_roblox};

    #[test]
    fn clean_directory_contents_removes_nested_entries_and_keeps_root() -> Result<(), String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "multiacc_iso_test_{}_{nanos}",
            std::process::id()
        ));
        let nested_a = root.join("sub_a");
        let nested_b = nested_a.join("sub_b");
        fs::create_dir_all(&nested_b).map_err(|e| e.to_string())?;

        fs::write(root.join("top.log"), b"a").map_err(|e| e.to_string())?;
        fs::write(nested_a.join("mid.tmp"), b"b").map_err(|e| e.to_string())?;
        fs::write(nested_b.join("deep.dat"), b"c").map_err(|e| e.to_string())?;

        let (files, dirs) = clean_directory_contents(&root);
        assert_eq!(files, 3);
        assert_eq!(dirs, 2);
        assert!(root.is_dir());
        assert_eq!(
            fs::read_dir(&root).map_err(|e| e.to_string())?.count(),
            0
        );

        let missing = root.join("does_not_exist");
        assert_eq!(clean_directory_contents(&missing), (0, 0));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn exe_name_matching_is_case_insensitive() {
        let mut buf = [0u16; 64];
        for (slot, ch) in buf.iter_mut().zip("RobloxPlayerBeta.exe".encode_utf16()) {
            *slot = ch;
        }
        assert!(exe_name_matches_roblox(&buf));

        let mut other = [0u16; 64];
        for (slot, ch) in other.iter_mut().zip("chrome.exe".encode_utf16()) {
            *slot = ch;
        }
        assert!(!exe_name_matches_roblox(&other));
    }
}
