//! NDJSON session queue writer (`sessions_queue.jsonl`) for decoupled Playnite importing.
//! Never touches Playnite's LiteDB database directly.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ipc::json_escape;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub exe: String,
    pub started_unix: u64,
    pub ended_unix: u64,
    pub duration_secs: u64,
}

impl SessionRecord {
    pub fn to_ndjson_line(&self) -> String {
        format!(
            r#"{{"exe":"{}","started_unix":{},"ended_unix":{},"duration_secs":{}}}"#,
            json_escape(&self.exe),
            self.started_unix,
            self.ended_unix,
            self.duration_secs
        )
    }
}

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn append_session_ndjson(path: &Path, rec: &SessionRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{}", rec.to_ndjson_line())?;
    file.flush()?;
    file.sync_data()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_ndjson_lines() {
        let dir = std::env::temp_dir().join(format!("ailand_guard_sess_{}", std::process::id()));
        let file = dir.join("sessions_queue.jsonl");
        let _ = fs::remove_dir_all(&dir);
        let r1 = SessionRecord {
            exe: "cs2.exe".into(),
            started_unix: 1000,
            ended_unix: 1045,
            duration_secs: 45,
        };
        append_session_ndjson(&file, &r1).unwrap();
        let raw = fs::read_to_string(&file).unwrap();
        assert_eq!(
            raw.trim(),
            r#"{"exe":"cs2.exe","started_unix":1000,"ended_unix":1045,"duration_secs":45}"#
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
