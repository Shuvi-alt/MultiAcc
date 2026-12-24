use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SPI_GETWORKAREA,
    SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetForegroundWindow, SetWindowPos, ShowWindow, SystemParametersInfoW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

const ROBLOX_EXE_NAME: &str = "robloxplayerbeta.exe";
const MIN_GAME_WINDOW_DIM: i32 = 120;
const OFF_SCREEN_PARK_LIMIT: i32 = -30_000;
const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
const THREAD_MATCH_MIN_DELTA_MS: i64 = -5_000;
const THREAD_MATCH_MAX_DELTA_MS: i64 = 60_000;
const FALLBACK_MIN_DELTA_MS: i64 = -2_000;
const FALLBACK_MAX_DELTA_MS: i64 = 10_000;
const LOG_HEADER_MAX_LINES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogHeader {
    pub thread_id: u32,
    pub origin_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogCandidate {
    pub path: PathBuf,
    pub thread_id: u32,
    pub origin_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackedProcess {
    pub pid: u32,
    pub started_ms: i64,
}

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

pub fn filetime_to_unix_ms(ft: FILETIME) -> Option<i64> {
    let ticks_100ns = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    let unix_100ns = ticks_100ns.checked_sub(WINDOWS_TO_UNIX_EPOCH_100NS)?;
    i64::try_from(unix_100ns / 10_000).ok()
}

pub fn process_created_ms(pid: u32) -> Option<i64> {
    if pid == 0 {
        return None;
    }
    // SAFETY: Requests only `PROCESS_QUERY_LIMITED_INFORMATION` (zero memory access).
    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let handle = ProcessHandle(raw_handle);

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `handle.0` is a valid process handle and all `FILETIME` pointers are valid stack locals.
    unsafe { GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) }.ok()?;
    filetime_to_unix_ms(creation)
}

pub fn same_process(tracked: Option<i64>, now: Option<i64>) -> bool {
    match (tracked, now) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

pub fn process_age(pid: u32) -> Option<Duration> {
    let created_ms = u64::try_from(process_created_ms(pid)?).ok()?;
    let created = UNIX_EPOCH + Duration::from_millis(created_ms);
    SystemTime::now().duration_since(created).ok()
}

pub fn kill_background_tray_roblox() -> Result<usize, String> {
    let pids = list_roblox_pids()?;
    let mut killed = 0usize;
    for pid in pids {
        let created_ms = process_created_ms(pid);
        if !process_has_visible_window(pid)
            && same_process(created_ms, process_created_ms(pid))
            && terminate_process(pid)
        {
            killed = killed.saturating_add(1);
        }
    }
    Ok(killed)
}

pub fn default_roblox_logs_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Roblox").join("logs"))
}

pub fn is_player_last_log_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with("_last.log")
        && lower.contains("_player_")
        && !lower.contains("_crashhandler")
        && !lower.contains("_installer_")
        && !lower.contains("_studio_")
}

pub fn parse_log_data_line(line: &str) -> Option<LogHeader> {
    let trimmed = line.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.splitn(4, ',');
    let ts_str = parts.next()?.trim();
    let elapsed_str = parts.next()?.trim();
    let tid_str = parts.next()?.trim();
    let _rest = parts.next()?;

    let ts_ms = parse_rfc3339_to_unix_ms(ts_str)?;
    let elapsed_secs: f64 = elapsed_str.parse().ok()?;
    if !elapsed_secs.is_finite() || elapsed_secs < 0.0 {
        return None;
    }

    let hex_tid = tid_str
        .strip_prefix("0x")
        .or_else(|| tid_str.strip_prefix("0X"))
        .unwrap_or(tid_str);
    if hex_tid.is_empty() {
        return None;
    }
    let thread_id = u32::from_str_radix(hex_tid, 16).ok()?;
    if thread_id == 0 {
        return None;
    }

    let elapsed_ms = (elapsed_secs * 1000.0).round() as i64;
    let origin_ms = ts_ms.saturating_sub(elapsed_ms);
    Some(LogHeader {
        thread_id,
        origin_ms,
    })
}

pub fn parse_log_file_header(path: &Path) -> Option<LogHeader> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    for _ in 0..LOG_HEADER_MAX_LINES {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            break;
        }
        if let Some(header) = parse_log_data_line(&line) {
            return Some(header);
        }
    }
    None
}

pub fn map_threads_to_pids() -> Result<HashMap<u32, u32>, String> {
    // SAFETY: `TH32CS_SNAPTHREAD` enumerates thread metadata only (no memory access).
    let raw_handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }
        .map_err(|err| format!("Failed to snapshot system threads: {err}"))?;
    let snapshot = ProcessHandle(raw_handle);

    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };

    // SAFETY: `snapshot.0` is a valid ToolHelp snapshot handle and `entry.dwSize` is initialized.
    if unsafe { Thread32First(snapshot.0, &mut entry) }.is_err() {
        return Ok(HashMap::new());
    }

    let mut map = HashMap::new();
    loop {
        if entry.th32ThreadID != 0 && entry.th32OwnerProcessID != 0 {
            map.insert(entry.th32ThreadID, entry.th32OwnerProcessID);
        }
        // SAFETY: `snapshot.0` is valid and `entry` has its initialized `dwSize`.
        if unsafe { Thread32Next(snapshot.0, &mut entry) }.is_err() {
            break;
        }
    }

    Ok(map)
}

pub fn match_logs_to_processes(
    processes: &[TrackedProcess],
    logs: &[LogCandidate],
    thread_to_pid: &HashMap<u32, u32>,
) -> HashMap<u32, PathBuf> {
    let mut matched: HashMap<u32, PathBuf> = HashMap::new();
    let mut used_logs: HashSet<usize> = HashSet::new();

    // Pass 1: Match by owning PID of header thread_id + origin_ms in -5s..+60s of started_ms.
    let mut thread_hits: Vec<(i64, i64, u32, usize)> = Vec::new();
    for proc in processes {
        for (log_idx, log) in logs.iter().enumerate() {
            if thread_to_pid.get(&log.thread_id) != Some(&proc.pid) {
                continue;
            }
            let delta = log.origin_ms.saturating_sub(proc.started_ms);
            if (THREAD_MATCH_MIN_DELTA_MS..=THREAD_MATCH_MAX_DELTA_MS).contains(&delta) {
                thread_hits.push((delta.abs(), log.origin_ms, proc.pid, log_idx));
            }
        }
    }
    thread_hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, pid, log_idx) in thread_hits {
        if !matched.contains_key(&pid) && !used_logs.contains(&log_idx) {
            matched.insert(pid, logs[log_idx].path.clone());
            used_logs.insert(log_idx);
        }
    }

    // Pass 2: Strict unambiguous timestamp fallback (-2s..+10s) only if thread matching found
    // nothing for a PID and only one unmatched log/PID pair fits.
    let unmatched_procs: Vec<TrackedProcess> = processes
        .iter()
        .copied()
        .filter(|p| !matched.contains_key(&p.pid))
        .collect();
    if unmatched_procs.is_empty() {
        return matched;
    }

    let unmatched_log_indices: Vec<usize> = (0..logs.len())
        .filter(|idx| !used_logs.contains(idx))
        .collect();
    if unmatched_log_indices.is_empty() {
        return matched;
    }

    let fits_fallback = |proc: &TrackedProcess, log: &LogCandidate| -> bool {
        if let Some(&owner_pid) = thread_to_pid.get(&log.thread_id)
            && owner_pid != proc.pid
        {
            return false;
        }
        let delta = log.origin_ms.saturating_sub(proc.started_ms);
        (FALLBACK_MIN_DELTA_MS..=FALLBACK_MAX_DELTA_MS).contains(&delta)
    };

    let mut proc_candidates: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut log_candidates: HashMap<usize, Vec<u32>> = HashMap::new();
    for proc in &unmatched_procs {
        for &log_idx in &unmatched_log_indices {
            if fits_fallback(proc, &logs[log_idx]) {
                proc_candidates.entry(proc.pid).or_default().push(log_idx);
                log_candidates.entry(log_idx).or_default().push(proc.pid);
            }
        }
    }

    for (pid, candidate_logs) in proc_candidates {
        if candidate_logs.len() == 1 {
            let log_idx = candidate_logs[0];
            if log_candidates.get(&log_idx).is_some_and(|p| p.len() == 1) {
                matched.insert(pid, logs[log_idx].path.clone());
            }
        }
    }

    matched
}

pub fn match_roblox_logs(
    logs_dir: &Path,
    processes: &[TrackedProcess],
) -> HashMap<u32, PathBuf> {
    if processes.is_empty() || !logs_dir.is_dir() {
        return HashMap::new();
    }
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return HashMap::new();
    };

    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name();
        if !is_player_last_log_name(&name.to_string_lossy()) {
            continue;
        }
        let path = entry.path();
        if let Some(header) = parse_log_file_header(&path) {
            candidates.push(LogCandidate {
                path,
                thread_id: header.thread_id,
                origin_ms: header.origin_ms,
            });
        }
    }

    if candidates.is_empty() {
        return HashMap::new();
    }

    let thread_to_pid = map_threads_to_pids().unwrap_or_default();
    match_logs_to_processes(processes, &candidates, &thread_to_pid)
}

fn parse_rfc3339_to_unix_ms(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let minute: u32 = s.get(14..16)?.parse().ok()?;
    let second_raw: u32 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second_raw > 60
    {
        return None;
    }
    let second = second_raw.min(59);

    let mut rest = s.get(19..)?;
    let mut frac_ms: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len == 0 {
            return None;
        }
        let frac_str = &after_dot[..digits_len];
        let mut ms = 0i64;
        let frac_bytes = frac_str.as_bytes();
        for i in 0..3 {
            let d = frac_bytes.get(i).map(|b| (b - b'0') as i64).unwrap_or(0);
            ms = ms * 10 + d;
        }
        frac_ms = ms;
        rest = &after_dot[digits_len..];
    }

    let tz_offset_ms: i64 = if rest.eq_ignore_ascii_case("z") {
        0
    } else if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') && rest.as_bytes()[3] == b':' {
        let sign: i64 = if rest.as_bytes()[0] == b'+' { 1 } else { -1 };
        let tz_h: i64 = rest.get(1..3)?.parse().ok()?;
        let tz_m: i64 = rest.get(4..6)?.parse().ok()?;
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60) * 1000
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs_of_day = (hour as i64) * 3600 + (minute as i64) * 60 + (second as i64);
    let total_ms = days
        .checked_mul(86_400_000)?
        .checked_add(secs_of_day.checked_mul(1000)?)?
        .checked_add(frac_ms)?
        .checked_sub(tz_offset_ms)?;
    Some(total_ms)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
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

fn is_real_window_rect(rect: RECT) -> bool {
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    width >= MIN_GAME_WINDOW_DIM
        && height >= MIN_GAME_WINDOW_DIM
        && rect.left > OFF_SCREEN_PARK_LIMIT
        && rect.top > OFF_SCREEN_PARK_LIMIT
}

unsafe fn is_active_game_window(hwnd: HWND) -> bool {
    // SAFETY: Read-only Win32 queries on the enumerated `hwnd`.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        if GetWindow(hwnd, GW_OWNER).is_ok() {
            return false;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            return true;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        is_real_window_rect(rect)
    }
}

unsafe extern "system" fn enum_pid_visible_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam.0` is the `&mut VisibleWindowSearch` pointer passed by
    // `process_has_visible_window` for the synchronous lifetime of `EnumWindows`.
    let state = unsafe { &mut *(lparam.0 as *mut VisibleWindowSearch) };

    // SAFETY: Read-only Win32 queries on the enumerated `hwnd`.
    let matches = unsafe {
        if !is_active_game_window(hwnd) {
            return BOOL(1);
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
    // SAFETY: Read-only Win32 queries on the enumerated `hwnd`.
    let is_candidate = unsafe {
        if !is_active_game_window(hwnd) {
            return BOOL(1);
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
    use std::collections::HashMap;
    use std::path::PathBuf;

    use windows::Win32::Foundation::{FILETIME, RECT};

    use super::{
        LogCandidate, LogHeader, TrackedProcess, WINDOWS_TO_UNIX_EPOCH_100NS, compute_grid,
        filetime_to_unix_ms, is_player_last_log_name, is_real_window_rect,
        match_logs_to_processes, parse_log_data_line, same_process,
    };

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

    #[test]
    fn real_window_rect_filters_tiny_and_offscreen_helpers() {
        assert!(is_real_window_rect(RECT {
            left: 100,
            top: 100,
            right: 900,
            bottom: 700,
        }));
        assert!(is_real_window_rect(RECT {
            left: -1920,
            top: 0,
            right: -1120,
            bottom: 600,
        }));
        assert!(!is_real_window_rect(RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }));
        assert!(!is_real_window_rect(RECT {
            left: 10,
            top: 10,
            right: 120,
            bottom: 120,
        }));
        assert!(!is_real_window_rect(RECT {
            left: -32000,
            top: -32000,
            right: -31000,
            bottom: -31000,
        }));
    }

    #[test]
    fn same_process_detects_pid_reuse_and_tolerates_unreadable_times() {
        assert!(same_process(Some(1_700_000_000_000), Some(1_700_000_000_000)));
        assert!(!same_process(Some(1_700_000_000_000), Some(1_700_000_005_000)));
        assert!(same_process(None, Some(1_700_000_000_000)));
        assert!(same_process(Some(1_700_000_000_000), None));
        assert!(same_process(None, None));
    }

    #[test]
    fn filetime_to_unix_ms_converts_accurately() {
        // Exactly Unix epoch (1970-01-01T00:00:00Z).
        let epoch_ft = FILETIME {
            dwLowDateTime: WINDOWS_TO_UNIX_EPOCH_100NS as u32,
            dwHighDateTime: (WINDOWS_TO_UNIX_EPOCH_100NS >> 32) as u32,
        };
        assert_eq!(filetime_to_unix_ms(epoch_ft), Some(0));

        // 2026-12-23T22:40:00.123Z -> 1_798_065_600_123 ms
        let sample_ms: u64 = 1_798_065_600_123;
        let ticks = WINDOWS_TO_UNIX_EPOCH_100NS + sample_ms * 10_000;
        let sample_ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        assert_eq!(filetime_to_unix_ms(sample_ft), Some(sample_ms as i64));

        // Pre-1970 FILETIME returns None safely.
        assert_eq!(
            filetime_to_unix_ms(FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            }),
            None
        );
    }

    #[test]
    fn player_last_log_name_filters_player_and_rejects_crash_handler() {
        assert!(is_player_last_log_name(
            "0.650.0.6500741_20261223T224000Z_Player_1A2B3_last.log"
        ));
        assert!(is_player_last_log_name("0.650_Player_AAA_last.log"));
        assert!(!is_player_last_log_name(
            "0.650.0.6500741_20261223T224000Z_CrashHandler_1A2B3_last.log"
        ));
        assert!(!is_player_last_log_name(
            "0.650_Player_CrashHandler_AAA_last.log"
        ));
        assert!(!is_player_last_log_name("0.650_Player_AAA.log"));
        assert!(!is_player_last_log_name("0.650_Studio_AAA_last.log"));
        assert!(!is_player_last_log_name("0.650_Installer_AAA_last.log"));
    }

    #[test]
    fn parse_log_data_line_extracts_hex_thread_id_and_origin_ms() {
        let line = "\u{feff}2026-12-23T22:40:02.500Z,2.500,3a4c,6 [FLog::Output] RobloxPlayerBeta starting";
        let parsed = parse_log_data_line(line);
        assert_eq!(
            parsed,
            Some(LogHeader {
                thread_id: 0x3a4c,
                origin_ms: 1_798_065_600_000,
            })
        );

        let with_0x = "1970-01-01T00:00:10.250Z,0.250,0x1F4,6 [FLog::Output] Hello";
        assert_eq!(
            parse_log_data_line(with_0x),
            Some(LogHeader {
                thread_id: 0x1F4,
                origin_ms: 10_000,
            })
        );

        assert_eq!(parse_log_data_line("not-a-valid-line"), None);
        assert_eq!(
            parse_log_data_line("2026-12-23T22:40:02.500Z,2.500,0,6 zero tid"),
            None
        );
    }

    #[test]
    fn match_logs_to_processes_disambiguates_two_simultaneous_clients() {
        let t0: i64 = 1_798_065_600_000;
        let procs = vec![
            TrackedProcess {
                pid: 1001,
                started_ms: t0,
            },
            TrackedProcess {
                pid: 2002,
                started_ms: t0 + 200,
            },
        ];
        let logs = vec![
            LogCandidate {
                path: PathBuf::from("client_b_Player_last.log"),
                thread_id: 0xBB02,
                origin_ms: t0 + 150,
            },
            LogCandidate {
                path: PathBuf::from("client_a_Player_last.log"),
                thread_id: 0xAA01,
                origin_ms: t0 + 300,
            },
        ];

        // Even though timestamps are interleaved (client B log slightly earlier than client A),
        // exact thread-ID ownership maps each PID to its true log.
        let mut thread_to_pid = HashMap::new();
        thread_to_pid.insert(0xAA01, 1001);
        thread_to_pid.insert(0xBB02, 2002);

        let matched = match_logs_to_processes(&procs, &logs, &thread_to_pid);
        assert_eq!(
            matched.get(&1001),
            Some(&PathBuf::from("client_a_Player_last.log"))
        );
        assert_eq!(
            matched.get(&2002),
            Some(&PathBuf::from("client_b_Player_last.log"))
        );

        // Without thread ownership, two simultaneous clients within -2s..+10s are ambiguous
        // so strict fallback refuses to guess.
        let empty_threads = HashMap::new();
        let ambiguous = match_logs_to_processes(&procs, &logs, &empty_threads);
        assert!(ambiguous.is_empty());

        // Single unambiguous process/log pair within -2s..+10s succeeds via fallback.
        let single_proc = vec![TrackedProcess {
            pid: 3003,
            started_ms: t0,
        }];
        let single_log = vec![LogCandidate {
            path: PathBuf::from("solo_Player_last.log"),
            thread_id: 0xCC03,
            origin_ms: t0 + 1_500,
        }];
        let fallback_ok = match_logs_to_processes(&single_proc, &single_log, &empty_threads);
        assert_eq!(
            fallback_ok.get(&3003),
            Some(&PathBuf::from("solo_Player_last.log"))
        );
    }
}
