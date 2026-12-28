use crate::events::LatencySummary;
use crate::replay::SongPlay;
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const LEDGER_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArmLabel {
    Champion,
    Challenger,
    /// Settings were changed by someone else, or cannot be matched to an arm.
    External,
    Unknown,
}

impl ArmLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Champion => "champion",
            Self::Challenger => "challenger",
            Self::External => "external",
            Self::Unknown => "unknown",
        }
    }
}

/// One song, with the settings that were active while it was played.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongRow {
    pub version: u32,
    pub play: SongPlay,
    pub arm: ArmLabel,
    pub knob: Option<String>,
    pub value: Option<Value>,
    pub settings_fingerprint: String,
    pub latency: LatencySummary,
    pub reward: f64,
    /// Excluded from the policy: failed runs, pauses, unknown settings.
    pub excluded: bool,
    pub exclude_reason: Option<String>,
    pub recorded_at: DateTime<Local>,
}

impl SongRow {
    pub fn usable(&self) -> bool {
        !self.excluded && matches!(self.arm, ArmLabel::Champion | ArmLabel::Challenger)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Promotion {
    pub at: DateTime<Local>,
    pub knob: String,
    pub from: Value,
    pub to: Value,
    pub effect: f64,
    pub songs: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rejection {
    pub at: DateTime<Local>,
    pub knob: String,
    pub value: Value,
    pub effect: f64,
    pub songs: usize,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub arm: ArmLabel,
    pub knob: String,
    pub value: Value,
    pub map: String,
    pub reward: f64,
    pub at: DateTime<Local>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub knob: String,
    pub value: Value,
    pub started_at: DateTime<Local>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    /// The value the tuner considers best for each managed knob.
    pub champion: HashMap<String, Value>,
    /// Values before the tuner changed anything, used for the report and for reverting.
    pub baseline: HashMap<String, Value>,
    pub candidate: Option<Candidate>,
    /// "knob=value" pairs that have already been decided.
    pub decided: Vec<String>,
    pub evidence: Vec<Observation>,
    pub promotions: Vec<Promotion>,
    pub rejections: Vec<Rejection>,
    pub frozen: bool,
    pub freeze_reason: Option<String>,
    pub last_arm: Option<ArmLabel>,
    /// What the tuner last wrote. Any difference at a song boundary means a manual change.
    pub last_applied: HashMap<String, Value>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: LEDGER_VERSION,
            champion: HashMap::new(),
            baseline: HashMap::new(),
            candidate: None,
            decided: Vec::new(),
            evidence: Vec::new(),
            promotions: Vec::new(),
            rejections: Vec::new(),
            frozen: false,
            freeze_reason: None,
            last_arm: None,
            last_applied: HashMap::new(),
        }
    }
}

impl State {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let state: Self = serde_json::from_str(
            &std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?,
        )
        .with_context(|| format!("parsing {}", path.display()))?;
        Ok(state)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(temp, path)?;
        Ok(())
    }

    pub fn freeze(&mut self, reason: impl Into<String>) {
        self.frozen = true;
        self.freeze_reason = Some(reason.into());
    }
}

/// Append-only JSONL ledger. Every song ever recorded stays readable with grep and jq.
#[derive(Debug)]
pub struct Ledger {
    path: PathBuf,
    rows: Vec<SongRow>,
}

impl Ledger {
    pub fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut rows = Vec::new();
        if path.exists() {
            for (index, line) in std::fs::read_to_string(&path)?.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                match serde_json::from_str(line) {
                    Ok(row) => rows.push(row),
                    Err(e) => anyhow::bail!(
                        "{}:{} is not a valid ledger row: {e}",
                        path.display(),
                        index + 1
                    ),
                }
            }
        }
        Ok(Self { path, rows })
    }

    pub fn rows(&self) -> &[SongRow] {
        &self.rows
    }

    pub fn append(&mut self, row: SongRow) -> Result<()> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        writeln!(file, "{}", serde_json::to_string(&row)?)?;
        self.rows.push(row);
        Ok(())
    }
}

pub fn fingerprint(settings: &Value, knobs: &[&str]) -> String {
    let mut parts = Vec::new();
    for knob in knobs {
        let path: Vec<&str> = knob.split('.').collect();
        let value = crate::util::get_path(settings, &path)
            .map(|value| value.to_string())
            .unwrap_or_else(|| "?".into());
        parts.push(format!("{knob}={value}"));
    }
    parts.join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_roundtrip() {
        let dir = std::env::temp_dir().join(format!("alvr-tuner-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("ledger.jsonl");
        let mut ledger = Ledger::open(path.clone()).unwrap();
        assert_eq!(ledger.rows().len(), 0);

        let row = SongRow {
            version: LEDGER_VERSION,
            play: crate::replay::SongPlay {
                replay_path: PathBuf::new(),
                hash: "hash".into(),
                song_name: "song".into(),
                difficulty: "Expert".into(),
                mode: "Standard".into(),
                score: 1,
                modifiers: String::new(),
                finished_at: Local::now(),
                started_at: Local::now(),
                duration_s: 1.0,
                notes: 10,
                good: 10,
                bad: 0,
                missed: 0,
                pauses: 0,
                failed: false,
                cuts: Default::default(),
            },
            arm: ArmLabel::Champion,
            knob: None,
            value: None,
            settings_fingerprint: "x".into(),
            latency: LatencySummary::default(),
            reward: 0.5,
            excluded: false,
            exclude_reason: None,
            recorded_at: Local::now(),
        };
        ledger.append(row).unwrap();

        let reloaded = Ledger::open(path).unwrap();
        assert_eq!(reloaded.rows().len(), 1);
        assert!(reloaded.rows()[0].usable());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
