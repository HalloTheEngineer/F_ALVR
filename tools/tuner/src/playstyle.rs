use crate::ledger::SongRow;

/// A cheap, explainable read on how the player is actually losing points, used to pick which
/// knob to test first. It is not a model: it only reorders the three live knobs.
#[derive(Debug, Clone)]
pub struct Playstyle {
    pub songs: usize,
    pub notes: usize,
    pub p95_time_dev_ms: f64,
    pub direction_error_rate: f64,
    pub miss_rate: f64,
    pub swing_rating: f64,
    /// Knob ids, most promising first.
    pub priority: Vec<&'static str>,
    pub summary: String,
}

pub const DEFAULT_PRIORITY: [&str; 3] = [
    "max_prediction_ms",
    "input_poll_divisor",
    "steamvr_pipeline_frames",
];

pub fn analyse(rows: &[SongRow]) -> Playstyle {
    let usable: Vec<&SongRow> = rows.iter().filter(|row| row.usable()).collect();
    if usable.is_empty() {
        return Playstyle {
            songs: 0,
            notes: 0,
            p95_time_dev_ms: 0.0,
            direction_error_rate: 0.0,
            miss_rate: 0.0,
            swing_rating: 0.0,
            priority: DEFAULT_PRIORITY.to_vec(),
            summary: "not enough songs yet".into(),
        };
    }

    let notes: f64 = usable.iter().map(|row| row.play.notes as f64).sum();
    let misses: f64 = usable.iter().map(|row| row.play.missed as f64).sum();
    let p95_time_dev_ms = median(
        usable
            .iter()
            .map(|row| row.play.cuts.time_dev_p95_abs_ms as f64),
    );
    let direction_error_rate = mean(usable.iter().map(|row| row.play.cuts.dir_err_rate as f64));
    let swing_rating = mean(
        usable
            .iter()
            .map(|row| (row.play.cuts.before_mean as f64 + row.play.cuts.after_mean as f64) / 2.0),
    );
    let miss_rate = if notes > 0.0 { misses / notes } else { 0.0 };

    let mut priority = Vec::new();
    let mut reasons = Vec::new();

    // Timing dispersion is the signal that reacts to prediction and polling, so it decides
    // whether prediction is tested first. A high miss rate with clean swings looks like the
    // controller samples are stale rather than mispredicted.
    if p95_time_dev_ms > 25.0 || miss_rate > 0.03 {
        priority.push("max_prediction_ms");
        reasons.push(format!(
            "timing error {p95_time_dev_ms:.0} ms, {:.2}% misses",
            miss_rate * 100.0
        ));
    }
    if direction_error_rate > 0.04 {
        priority.push("input_poll_divisor");
        reasons.push(format!(
            "{:.1}% wrong cut direction",
            direction_error_rate * 100.0
        ));
    }

    for knob in DEFAULT_PRIORITY {
        if !priority.contains(&knob) {
            priority.push(knob);
        }
    }

    let summary = if reasons.is_empty() {
        format!(
            "timing is tight ({p95_time_dev_ms:.0} ms p95); starting with prediction to look for headroom"
        )
    } else {
        reasons.join("; ")
    };

    Playstyle {
        songs: usable.len(),
        notes: notes as usize,
        p95_time_dev_ms,
        direction_error_rate,
        miss_rate,
        swing_rating,
        priority,
        summary,
    }
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let mut sum = 0.0;
    let mut count = 0;
    for value in values {
        sum += value;
        count += 1;
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut values: Vec<f64> = values.collect();
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    values[values.len() / 2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::{CutMetrics, SongPlay};
    use chrono::Local;
    use std::path::PathBuf;

    fn row(p95_ms: f32, dir_err: f32, missed: usize, notes: usize) -> SongRow {
        let mut row = SongRow {
            version: 1,
            play: SongPlay {
                replay_path: PathBuf::new(),
                hash: "h".into(),
                song_name: "s".into(),
                difficulty: "Expert".into(),
                mode: "Standard".into(),
                score: 100,
                modifiers: String::new(),
                finished_at: Local::now(),
                started_at: Local::now(),
                duration_s: 1.0,
                notes,
                good: notes - missed,
                bad: 0,
                missed,
                pauses: 0,
                failed: false,
                cuts: CutMetrics {
                    time_dev_p95_abs_ms: p95_ms,
                    dir_err_rate: dir_err,
                    before_mean: 0.9,
                    after_mean: 0.9,
                    ..Default::default()
                },
            },
            arm: crate::ledger::ArmLabel::Champion,
            knob: None,
            value: None,
            settings_fingerprint: String::new(),
            latency: Default::default(),
            reward: 0.5,
            excluded: false,
            exclude_reason: None,
            recorded_at: Local::now(),
        };
        row.reward = row.play.reward();
        row
    }

    #[test]
    fn loose_timing_prioritises_prediction() {
        let rows = vec![row(40.0, 0.0, 1, 200), row(45.0, 0.0, 2, 200)];
        let playstyle = analyse(&rows);
        assert_eq!(playstyle.priority[0], "max_prediction_ms");
    }

    #[test]
    fn direction_errors_prioritise_polling() {
        let rows = vec![row(12.0, 0.10, 0, 200), row(12.0, 0.12, 0, 200)];
        let playstyle = analyse(&rows);
        assert_eq!(playstyle.priority[0], "input_poll_divisor");
    }

    #[test]
    fn defaults_without_enough_data() {
        let playstyle = analyse(&[]);
        assert_eq!(playstyle.priority, DEFAULT_PRIORITY.to_vec());
    }
}
