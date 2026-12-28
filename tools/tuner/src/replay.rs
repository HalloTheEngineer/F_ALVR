use anyhow::{Context, Result};
use bsor::prelude::*;
use bsor::replay::note::NoteEventType;
use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

/// Everything a single play contributes to the ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SongPlay {
    pub replay_path: PathBuf,
    pub hash: String,
    pub song_name: String,
    pub difficulty: String,
    pub mode: String,
    pub score: i64,
    pub modifiers: String,
    pub finished_at: DateTime<Local>,
    pub started_at: DateTime<Local>,
    pub duration_s: f32,
    pub notes: usize,
    pub good: usize,
    pub bad: usize,
    pub missed: usize,
    pub pauses: usize,
    pub failed: bool,
    pub cuts: CutMetrics,
}

/// Per-note aggregates. All of these are scale-free enough to compare across maps.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct CutMetrics {
    pub time_dev_median_ms: f32,
    /// 95th percentile of the absolute timing error. This is the main "feel" signal.
    pub time_dev_p95_abs_ms: f32,
    pub dir_err_rate: f32,
    pub too_soon_rate: f32,
    pub before_mean: f32,
    pub after_mean: f32,
    pub saber_speed_median: f32,
    pub cut_distance_mean: f32,
}

impl SongPlay {
    /// reward_v1: scale-free outcome in roughly [-1, 1]. Higher is better.
    ///
    /// Timing error is the dominant term because it is the only signal that reacts to input and
    /// prediction latency without depending on the map.
    pub fn reward(&self) -> f64 {
        let notes = self.notes.max(1) as f64;
        let good_rate = self.good as f64 / notes;
        let bad_rate = self.bad as f64 / notes;
        let miss_rate = self.missed as f64 / notes;
        let timing = (self.cuts.time_dev_p95_abs_ms as f64 / 50.0).clamp(0.0, 1.0);
        let swing = (self.cuts.before_mean as f64 + self.cuts.after_mean as f64) / 2.0;

        good_rate - miss_rate - 0.5 * bad_rate - 0.5 * self.cuts.dir_err_rate as f64 - 0.25 * timing
            + 0.05 * swing.min(1.0)
    }

    pub fn accuracy_proxy(&self) -> f32 {
        let notes = self.notes.max(1) as f32;
        ((self.good as f32 - 0.5 * self.bad as f32) / notes).clamp(0.0, 1.0)
    }

    pub fn map_id(&self) -> String {
        format!("{}|{}|{}", self.hash, self.difficulty, self.mode)
    }
}

pub fn parse_replay(path: &Path) -> Result<SongPlay> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut reader = BufReader::new(file);

    let index = ReplayIndex::index(&mut reader)
        .map_err(|e| anyhow::anyhow!("indexing replay {}: {e:?}", path.display()))?;
    let notes = index
        .notes
        .load(&mut reader)
        .map_err(|e| anyhow::anyhow!("reading notes of {}: {e:?}", path.display()))?;
    let pauses = index.pauses;

    let info = &index.info;
    let duration_s = notes
        .iter()
        .map(|note| note.event_time)
        .fold(0.0f32, f32::max);
    let failed = info.fail_time > 0.0;

    // The replay is written when the song ends, so the file time is a reliable finish marker.
    // BeatLeader's own timestamp can be either the start or the save time depending on version,
    // so taking the later of the two is correct for a freshly written replay either way.
    let file_time = std::fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Local>::from);
    let finished_at = unix_timestamp(info.timestamp)
        .into_iter()
        .chain(file_time)
        .max()
        .unwrap_or_else(Local::now);
    let started_at = finished_at - chrono::Duration::milliseconds((duration_s * 1000.0) as i64);

    let cuts = CutMetrics::from_notes(&notes);

    let mut good = 0;
    let mut bad = 0;
    let mut missed = 0;
    for note in notes.iter() {
        if note.event_type == NoteEventType::Bomb {
            continue;
        }
        match note.event_type {
            NoteEventType::Good => good += 1,
            NoteEventType::Bad => bad += 1,
            NoteEventType::Miss => missed += 1,
            _ => {}
        }
    }

    Ok(SongPlay {
        replay_path: path.to_owned(),
        hash: info.hash.clone(),
        song_name: info.song_name.clone(),
        difficulty: info.difficulty.clone(),
        mode: info.mode.clone(),
        score: info.score as i64,
        modifiers: info.modifiers.clone(),
        finished_at,
        started_at,
        duration_s,
        notes: good + bad + missed,
        good,
        bad,
        missed,
        pauses: pauses.len() as usize,
        failed,
        cuts,
    })
}

impl CutMetrics {
    pub fn from_notes(notes: &[bsor::replay::note::Note]) -> Self {
        let mut time_devs: Vec<f64> = Vec::new();
        let mut abs_time_devs: Vec<f64> = Vec::new();
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut speeds: Vec<f64> = Vec::new();
        let mut distances = Vec::new();
        let mut direction_errors = 0usize;
        let mut too_soon = 0usize;
        let mut cuts = 0usize;

        for note in notes {
            if note.event_type == NoteEventType::Bomb {
                continue;
            }
            let Some(cut) = &note.cut_info else {
                continue;
            };
            cuts += 1;
            let deviation_ms = cut.time_deviation as f64 * 1000.0;
            time_devs.push(deviation_ms);
            abs_time_devs.push(deviation_ms.abs());
            before.push(cut.before_cut_rating);
            after.push(cut.after_cut_rating);
            speeds.push(cut.saber_speed as f64);
            distances.push(cut.cut_distance_to_center);
            if !cut.direction_ok {
                direction_errors += 1;
            }
            if cut.was_cut_too_soon {
                too_soon += 1;
            }
        }

        if cuts == 0 {
            return Self::default();
        }

        let cuts_f = cuts as f32;
        Self {
            time_dev_median_ms: crate::util::quantile(&mut time_devs, 0.5) as f32,
            time_dev_p95_abs_ms: crate::util::quantile(&mut abs_time_devs, 0.95) as f32,
            dir_err_rate: direction_errors as f32 / cuts_f,
            too_soon_rate: too_soon as f32 / cuts_f,
            before_mean: before.iter().sum::<f32>() / cuts_f,
            after_mean: after.iter().sum::<f32>() / cuts_f,
            saber_speed_median: crate::util::quantile(&mut speeds, 0.5) as f32,
            cut_distance_mean: distances.iter().sum::<f32>() / cuts_f,
        }
    }
}

fn unix_timestamp(seconds: u32) -> Option<DateTime<Local>> {
    if seconds == 0 {
        return None;
    }
    let utc = chrono::Utc.timestamp_opt(seconds as i64, 0).single()?;
    // Guard against bogus values in old replays.
    let now = chrono::Utc::now();
    if (now - utc).num_days().abs() > 2 {
        return None;
    }
    Some(utc.with_timezone(&Local))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bsor::replay::note::{ColorType, CutDirection, NoteCutInfo, NoteScoringType};
    use bsor::replay::vector::Vector3;

    fn cut(time_deviation_s: f32, direction_ok: bool) -> NoteCutInfo {
        NoteCutInfo {
            speed_ok: true,
            direction_ok,
            saber_type_ok: true,
            was_cut_too_soon: false,
            saber_speed: 8.0,
            saber_dir: Vector3 {
                x: 0.0,
                y: 1.0,
                z: 0.0,
            },
            saber_type: ColorType::Red,
            time_deviation: time_deviation_s,
            cut_dir_deviation: 1.0,
            cut_point: Vector3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            cut_normal: Vector3 {
                x: 0.0,
                y: 0.0,
                z: 1.0,
            },
            cut_distance_to_center: 0.05,
            cut_angle: 10.0,
            before_cut_rating: 0.9,
            after_cut_rating: 0.8,
        }
    }

    fn note(event: NoteEventType, cut_info: Option<NoteCutInfo>) -> bsor::replay::note::Note {
        bsor::replay::note::Note {
            scoring_type: NoteScoringType::Normal,
            line_idx: 0,
            line_layer: 0,
            color_type: ColorType::Red,
            cut_direction: CutDirection::Dot,
            event_time: 1.0,
            spawn_time: 0.0,
            event_type: event,
            cut_info,
        }
    }

    #[test]
    fn metrics_from_notes() {
        let notes = vec![
            note(NoteEventType::Good, Some(cut(0.010, true))),
            note(NoteEventType::Good, Some(cut(-0.020, true))),
            note(NoteEventType::Bad, Some(cut(0.030, false))),
            note(NoteEventType::Miss, None),
        ];

        let metrics = CutMetrics::from_notes(&notes);
        assert_eq!(metrics.dir_err_rate, 1.0 / 3.0);
        assert!((metrics.time_dev_p95_abs_ms - 30.0).abs() < 1e-3);
        assert!((metrics.before_mean - 0.9).abs() < 1e-6);
    }

    #[test]
    fn reward_prefers_clean_play() {
        let base = SongPlay {
            replay_path: PathBuf::new(),
            hash: "h".into(),
            song_name: "s".into(),
            difficulty: "Expert".into(),
            mode: "Standard".into(),
            score: 0,
            modifiers: String::new(),
            finished_at: Local::now(),
            started_at: Local::now(),
            duration_s: 100.0,
            notes: 100,
            good: 98,
            bad: 1,
            missed: 1,
            pauses: 0,
            failed: false,
            cuts: CutMetrics {
                time_dev_p95_abs_ms: 15.0,
                dir_err_rate: 0.01,
                before_mean: 0.9,
                after_mean: 0.9,
                ..Default::default()
            },
        };

        let mut worse = base.clone();
        worse.missed = 6;
        worse.good = 93;
        worse.cuts.time_dev_p95_abs_ms = 40.0;

        assert!(base.reward() > worse.reward());
    }
}
