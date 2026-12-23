use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SPI_GETWORKAREA,
    SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetForegroundWindow, SetWindowPos, ShowWindow, SystemParametersInfoW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

const ROBLOX_EXE_NAME: &str = "robloxplayerbeta.exe";

struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid process handle opened by `OpenProcess` and owned exclusively here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn find_roblox_windows() -> Result<Vec<HWND>, String> {
    let mut windows: Vec<HWND> = Vec::new();
    let ptr = (&raw mut windows) as isize;

    // SAFETY: `enum_window_proc` only accesses `windows` via `lparam` during this synchronous
    // `EnumWindows` call, while `windows` stays alive on this stack frame.
    unsafe { EnumWindows(Some(enum_window_proc), LPARAM(ptr)) }
        .map_err(|err| format!("Failed to enumerate desktop windows: {err}"))?;

    // Sort by HWND handle value so repeated grid arrangements keep stable cell assignments.
    windows.sort_by_key(|hwnd| hwnd.0 as usize);
    Ok(windows)
}

pub fn arrange_in_grid() -> Result<usize, String> {
    let windows = find_roblox_windows()?;
    if windows.is_empty() {
        return Ok(0);
    }

    let work_area = primary_work_area()?;
    let work_w = work_area.right - work_area.left;
    let work_h = work_area.bottom - work_area.top;
    if work_w <= 0 || work_h <= 0 {
        return Err("Primary monitor work area is invalid.".to_string());
    }

    let (cols, rows) = compute_grid(windows.len());
    let cell_w = work_w / cols as i32;
    let cell_h = work_h / rows as i32;

    for (idx, hwnd) in windows.iter().copied().enumerate() {
        let col = (idx % cols) as i32;
        let row = (idx / cols) as i32;

        let x = work_area.left + col * cell_w;
        let y = work_area.top + row * cell_h;
        let w = if col + 1 == cols as i32 {
            work_area.right - x
        } else {
            cell_w
        };
        let h = if row + 1 == rows as i32 {
            work_area.bottom - y
        } else {
            cell_h
        };

        // SAFETY: `hwnd` was returned by `EnumWindows` as a top-level Roblox window.
        // Restoring first ensures minimized or maximized windows can be resized cleanly.
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE)
                .map_err(|err| format!("Failed to position Roblox window: {err}"))?;
        }
    }

    Ok(windows.len())
}

pub fn bring_all_to_front() -> Result<usize, String> {
    let windows = find_roblox_windows()?;
    if windows.is_empty() {
        return Ok(0);
    }

    for hwnd in windows.iter().copied() {
        // SAFETY: `hwnd` was returned by `EnumWindows` as a top-level Roblox window.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    Ok(windows.len())
}

pub fn minimize_all() -> Result<usize, String> {
    let windows = find_roblox_windows()?;
    if windows.is_empty() {
        return Ok(0);
    }

    for hwnd in windows.iter().copied() {
        // SAFETY: `hwnd` was returned by `EnumWindows` as a top-level Roblox window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }

    Ok(windows.len())
}

pub fn process_has_visible_window(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let mut state = VisibleWindowSearch { pid, found: false };
    let ptr = (&raw mut state) as isize;

    // SAFETY: `enum_pid_visible_window_proc` only accesses `state` via `lparam` during this
    // synchronous `EnumWindows` call while `state` stays alive on this stack frame.
    let _ = unsafe { EnumWindows(Some(enum_pid_visible_window_proc), LPARAM(ptr)) };
    state.found
}

pub fn terminate_process(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: Requests only `PROCESS_TERMINATE` (zero memory access) for hidden tray Roblox PIDs.
    let Ok(raw_handle) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }) else {
        return false;
    };
    let handle = ProcessHandle(raw_handle);
    // SAFETY: `handle.0` is a valid process handle with `PROCESS_TERMINATE` access.
    unsafe { TerminateProcess(handle.0, 0) }.is_ok()
}

pub fn list_roblox_pids() -> Result<Vec<u32>, String> {
    // SAFETY: `TH32CS_SNAPPROCESS` with pid 0 enumerates process metadata only (no memory access).
    let raw_handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(|err| format!("Failed to snapshot running processes: {err}"))?;
    let snapshot = ProcessHandle(raw_handle);

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    // SAFETY: `snapshot.0` is a valid ToolHelp snapshot handle and `entry.dwSize` is initialized.
    if unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_err() {
        return Ok(Vec::new());
    }

    let mut pids = Vec::new();
    loop {
        if exe_name_matches_roblox(&entry.szExeFile) && entry.th32ProcessID != 0 {
            pids.push(entry.th32ProcessID);
        }

        // SAFETY: `snapshot.0` is valid and `entry` has its initialized `dwSize`.
        if unsafe { Process32NextW(snapshot.0, &mut entry) }.is_err() {
            break;
        }
    }

    Ok(pids)
}

fn exe_name_matches_roblox(wide_buf: &[u16]) -> bool {
    let len = wide_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(wide_buf.len());
    let name = String::from_utf16_lossy(&wide_buf[..len]);
    name.eq_ignore_ascii_case(ROBLOX_EXE_NAME)
}

struct VisibleWindowSearch {
    pid: u32,
    found: bool,
}

unsafe extern "system" fn enum_pid_visible_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam.0` is the `&mut VisibleWindowSearch` pointer passed by
    // `process_has_visible_window` for the synchronous lifetime of `EnumWindows`.
    let state = unsafe { &mut *(lparam.0 as *mut VisibleWindowSearch) };

    // SAFETY: Read-only Win32 queries on the enumerated `hwnd`.
    let matches = unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if GetWindow(hwnd, GW_OWNER).is_ok() {
            return BOOL(1);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }
        if !IsIconic(hwnd).as_bool() {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err()
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return BOOL(1);
            }
        }
        let mut win_pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
        win_pid == state.pid
    };

    if matches {
        state.found = true;
        return BOOL(0);
    }

    BOOL(1)
}

fn primary_work_area() -> Result<RECT, String> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid mutable `RECT` for `SPI_GETWORKAREA`.
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut rect).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .map_err(|err| format!("Failed to query desktop work area: {err}"))?;
    Ok(rect)
}

fn compute_grid(count: usize) -> (usize, usize) {
    if count <= 1 {
        return (1, 1);
    }
    let cols = (count as f64).sqrt().ceil() as usize;
    let rows = count.div_ceil(cols);
    (cols, rows)
}

fn is_roblox_process(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    // SAFETY: Requests only limited query rights (no memory access) to read the process image path.
    let Ok(raw_handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let handle = ProcessHandle(raw_handle);

    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is a valid mutable UTF-16 buffer of length `len` for `QueryFullProcessImageNameW`.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
    };
    if !ok || len == 0 {
        return false;
    }

    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let file_name = path.rsplit(['\\', '/']).next().unwrap_or("");
    file_name.eq_ignore_ascii_case(ROBLOX_EXE_NAME)
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `IsWindowVisible`, `GetWindow`, `GetWindowLongW`, `IsIconic`, `GetWindowRect`, and
    // `GetWindowThreadProcessId` are read-only queries on the enumerated `hwnd`.
    let is_candidate = unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if GetWindow(hwnd, GW_OWNER).is_ok() {
            return BOOL(1);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }

        if !IsIconic(hwnd).as_bool() {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err()
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return BOOL(1);
            }
        }

        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        is_roblox_process(pid)
    };

    if is_candidate {
        // SAFETY: `lparam.0` is the `&mut Vec<HWND>` pointer passed by `find_roblox_windows`
        // for the synchronous lifetime of `EnumWindows`.
        let list = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        list.push(hwnd);
    }

    BOOL(1)
}

#[cfg(test)]
mod tests {
    use super::compute_grid;

    #[test]
    fn grid_dimensions_are_balanced() {
        assert_eq!(compute_grid(1), (1, 1));
        assert_eq!(compute_grid(2), (2, 1));
        assert_eq!(compute_grid(3), (2, 2));
        assert_eq!(compute_grid(4), (2, 2));
        assert_eq!(compute_grid(5), (3, 2));
        assert_eq!(compute_grid(6), (3, 2));
        assert_eq!(compute_grid(9), (3, 3));
    }
}
