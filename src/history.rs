use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const MAX_HISTORY_ENTRIES: usize = 100;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionOutcome {
    NormalExit,
    UnexpectedDrop,
    LaunchFailed,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    pub account_id: u64,
    pub username: String,
    pub place_id: u64,
    pub started_at: u64,
    pub ended_at: u64,
    pub duration_secs: u64,
    pub exit_code: Option<i32>,
    pub outcome: SessionOutcome,
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DropSummary {
    pub total_sessions: usize,
    pub normal_exits: usize,
    pub unexpected_drops: usize,
    pub launch_failures: usize,
    pub total_duration_secs: u64,
}

pub fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn classify_exit(exit_code: Option<i32>) -> SessionOutcome {
    match exit_code {
        Some(0) => SessionOutcome::NormalExit,
        _ => SessionOutcome::UnexpectedDrop,
    }
}

pub fn compute_drop_summary(records: &[SessionRecord]) -> DropSummary {
    let mut summary = DropSummary::default();
    for rec in records {
        summary.total_sessions += 1;
        summary.total_duration_secs = summary.total_duration_secs.saturating_add(rec.duration_secs);
        match rec.outcome {
            SessionOutcome::NormalExit => summary.normal_exits += 1,
            SessionOutcome::UnexpectedDrop => summary.unexpected_drops += 1,
            SessionOutcome::LaunchFailed => summary.launch_failures += 1,
        }
    }
    summary
}

pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem_secs = secs % 60;
        format!("{mins}m {rem_secs:02}s")
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        format!("{hours}h {mins:02}m")
    }
}

fn history_file_path() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA")
        .ok_or_else(|| "APPDATA environment variable is not set.".to_string())?;
    Ok(PathBuf::from(appdata).join("MultiAcc").join("history.jsonl"))
}

pub fn append_record(record: &SessionRecord) -> Result<(), String> {
    let path = history_file_path()?;
    append_record_to_path(&path, record)
}

pub fn load_recent_records(max_entries: usize) -> Vec<SessionRecord> {
    match history_file_path() {
        Ok(path) => load_recent_records_from_path(&path, max_entries),
        Err(_) => Vec::new(),
    }
}

pub fn clear_history() -> Result<(), String> {
    let path = history_file_path()?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("Failed to clear session history: {err}")),
    }
}

fn append_record_to_path(path: &Path, record: &SessionRecord) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create history directory: {err}"))?;
    }
    let mut line = serde_json::to_string(record)
        .map_err(|_| "Failed to serialize session history record.".to_string())?;
    line.push('\n');

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|err| format!("Failed to open history file: {err}"))?;
    file.write_all(line.as_bytes())
        .map_err(|err| format!("Failed to write session history: {err}"))
}

fn load_recent_records_from_path(path: &Path, max_entries: usize) -> Vec<SessionRecord> {
    if max_entries == 0 {
        return Vec::new();
    }
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut all = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<SessionRecord>(trimmed) {
            all.push(record);
        }
    }
    all.reverse();
    all.truncate(max_entries);
    all
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        DropSummary, SessionOutcome, SessionRecord, append_record_to_path, classify_exit,
        compute_drop_summary, format_duration, load_recent_records_from_path,
    };

    fn unique_temp_file(tag: &str) -> Result<std::path::PathBuf, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multiacc_hist_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir.join("history.jsonl"))
    }

    fn sample_record(id: u64, outcome: SessionOutcome, dur: u64, code: Option<i32>) -> SessionRecord {
        SessionRecord {
            account_id: id,
            username: format!("user{id}"),
            place_id: 4483381587,
            started_at: 1_700_000_000,
            ended_at: 1_700_000_000 + dur,
            duration_secs: dur,
            exit_code: code,
            outcome,
            note: None,
        }
    }

    #[test]
    fn append_and_load_recent_records_round_trip() -> Result<(), String> {
        let path = unique_temp_file("roundtrip")?;
        let r1 = sample_record(1, SessionOutcome::NormalExit, 120, Some(0));
        let r2 = sample_record(2, SessionOutcome::UnexpectedDrop, 300, Some(-1073741819));
        let r3 = sample_record(3, SessionOutcome::LaunchFailed, 0, None);

        append_record_to_path(&path, &r1)?;
        {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&path)
                .map_err(|e| e.to_string())?;
            f.write_all(b"not valid json line\n")
                .map_err(|e| e.to_string())?;
        }
        append_record_to_path(&path, &r2)?;
        append_record_to_path(&path, &r3)?;

        let recent = load_recent_records_from_path(&path, 2);
        let _ = path.parent().map(fs::remove_dir_all);

        assert_eq!(recent, vec![r3, r2]);
        Ok(())
    }

    #[test]
    fn classify_exit_handles_zero_nonzero_and_none() {
        assert_eq!(classify_exit(Some(0)), SessionOutcome::NormalExit);
        assert_eq!(classify_exit(Some(1)), SessionOutcome::UnexpectedDrop);
        assert_eq!(
            classify_exit(Some(-1073741819)),
            SessionOutcome::UnexpectedDrop
        );
        assert_eq!(classify_exit(None), SessionOutcome::UnexpectedDrop);
    }

    #[test]
    fn compute_drop_summary_tallies_outcomes_and_duration() {
        let records = vec![
            sample_record(1, SessionOutcome::NormalExit, 100, Some(0)),
            sample_record(2, SessionOutcome::UnexpectedDrop, 250, Some(-1)),
            sample_record(3, SessionOutcome::UnexpectedDrop, 50, None),
            sample_record(4, SessionOutcome::LaunchFailed, 0, None),
        ];
        assert_eq!(
            compute_drop_summary(&records),
            DropSummary {
                total_sessions: 4,
                normal_exits: 1,
                unexpected_drops: 2,
                launch_failures: 1,
                total_duration_secs: 400,
            }
        );
    }

    #[test]
    fn format_duration_formats_seconds_minutes_and_hours() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(45), "45s");
        assert_eq!(format_duration(725), "12m 05s");
        assert_eq!(format_duration(4440), "1h 14m");
    }
}
