use crate::events::LatencySummary;
use crate::ledger::{ArmLabel, Ledger, Promotion, Rejection, State};
use crate::policy::{Knob, PolicyOptions};
use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;

pub struct Report {
    pub markdown: String,
    pub recommended: Value,
}

pub fn build(ledger: &Ledger, state: &State, options: &PolicyOptions, knobs: &[Knob]) -> Report {
    let rows = ledger.rows();
    let usable: Vec<_> = rows.iter().filter(|row| row.usable()).collect();

    let mut markdown = String::new();
    markdown.push_str("# ALVR tuner report\n\n");
    markdown.push_str(&format!(
        "Generated {} - {} songs recorded, {} usable for tuning.\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        rows.len(),
        usable.len()
    ));

    if !state.frozen {
        markdown.push_str(&format!(
            "Exploration rate {}%, minimum {} songs per arm, noise floor {:.3}.\n\n",
            (options.explore_rate * 100.0).round(),
            options.min_songs_per_arm,
            options.noise_floor
        ));
    } else {
        markdown.push_str(&format!(
            "**Frozen**: {}\n\n",
            state
                .freeze_reason
                .as_deref()
                .unwrap_or("no reason recorded")
        ));
    }

    markdown.push_str("## Champion\n\n| setting | baseline | champion |\n|---|---|---|\n");
    let mut champion_ids: Vec<&String> = state.champion.keys().collect();
    champion_ids.sort();
    for id in champion_ids {
        let champion = &state.champion[id];
        let baseline = state.baseline.get(id).cloned().unwrap_or(Value::Null);
        markdown.push_str(&format!(
            "| {id} | {} | {} |\n",
            shorten(&baseline),
            shorten(champion)
        ));
    }
    markdown.push('\n');

    markdown.push_str("## Decisions\n\n");
    if state.promotions.is_empty() && state.rejections.is_empty() {
        markdown.push_str("No decisions yet.\n\n");
    }
    for Promotion {
        at,
        knob,
        from,
        to,
        effect,
        songs,
    } in &state.promotions
    {
        markdown.push_str(&format!(
            "- {} promoted {knob}: {} -> {} (effect {:+.3}, {songs} songs)\n",
            at.format("%m-%d %H:%M"),
            shorten(from),
            shorten(to),
            effect
        ));
    }
    for Rejection {
        at,
        knob,
        value,
        effect,
        songs,
        reason,
    } in &state.rejections
    {
        markdown.push_str(&format!(
            "- {} rejected {knob}={} ({reason}, effect {:+.3}, {songs} songs)\n",
            at.format("%m-%d %H:%M"),
            shorten(value),
            effect
        ));
    }
    markdown.push('\n');

    markdown.push_str("## Arms\n\n| arm | songs | reward | accuracy | p95 tim. dev | latency p50 |\n|---|---|---|---|---|---|\n");
    for (label, name) in [
        (ArmLabel::Champion, "champion"),
        (ArmLabel::Challenger, "challenger"),
        (ArmLabel::External, "external"),
    ] {
        let data: Vec<_> = if label == ArmLabel::External {
            rows.iter().filter(|row| row.arm == label).collect()
        } else {
            usable
                .iter()
                .filter(|row| row.arm == label)
                .copied()
                .collect()
        };
        if data.is_empty() {
            continue;
        }
        let reward = mean_of(data.iter().map(|row| row.reward));
        let accuracy = mean_of(data.iter().map(|row| row.play.accuracy_proxy() as f64));
        let timing = mean_of(
            data.iter()
                .map(|row| row.play.cuts.time_dev_p95_abs_ms as f64),
        );
        let latency = mean_of(
            data.iter()
                .map(|row| row.latency.total_p50_ms as f64)
                .filter(|value| *value > 0.0),
        );
        markdown.push_str(&format!(
            "| {name} | {} | {:+.3} | {:.1}% | {:.1} ms | {:.1} ms |\n",
            data.len(),
            reward,
            accuracy * 100.0,
            timing,
            latency
        ));
    }
    markdown.push('\n');

    let latency = latest_latency(rows);
    if latency.samples > 0 {
        markdown.push_str(&format!(
            "## Latency\n\nLast window: p50 {:.1} ms, p95 {:.1} ms, encoder {:.1} ms, decoder {:.1} ms, decoder queue {:.1} ms, network {:.1} ms, {:.0}/{:.0} fps, {:.0} Mbps.\n\n",
            latency.total_p50_ms,
            latency.total_p95_ms,
            latency.encoder_mean_ms,
            latency.decoder_mean_ms,
            latency.decoder_queue_mean_ms,
            latency.network_mean_ms,
            latency.client_fps_mean,
            latency.server_fps_mean,
            latency.bitrate_mbps_mean
        ));
    }

    let playstyle = crate::playstyle::analyse(rows);
    markdown.push_str(
        "## Playstyle

",
    );
    markdown.push_str(&format!(
        "- {} songs, {} notes: p95 timing error {:.0} ms, {:.1}% direction errors, {:.2}% misses, swing {:.2}
",
        playstyle.songs,
        playstyle.notes,
        playstyle.p95_time_dev_ms,
        playstyle.direction_error_rate * 100.0,
        playstyle.miss_rate * 100.0,
        playstyle.swing_rating
    ));
    markdown.push_str(&format!(
        "- tuning order: {} ({})

",
        playstyle.priority.join(" -> "),
        playstyle.summary
    ));

    markdown.push_str(
        "## Scope

| setting | class | candidates |
|---|---|---|
",
    );
    for knob in knobs {
        let class = match knob.class {
            crate::policy::KnobClass::Live => "live",
            crate::policy::KnobClass::Reconnect => "restart",
        };
        let candidates: Vec<String> = knob.values.iter().map(shorten).collect();
        markdown.push_str(&format!(
            "| {} | {class} | {} |
",
            knob.id,
            candidates.join(", ")
        ));
    }
    markdown.push_str(
        "
Live settings are changed between songs. Restart settings are only reported: they interrupt the stream, so they belong in a separate block.

",
    );

    let recommended = json!({
        "generated_at": chrono::Local::now().to_rfc3339(),
        "champion": state.champion,
        "baseline": state.baseline,
        "promotions": state.promotions,
        "rejections": state.rejections,
        "songs": rows.len(),
    });

    Report {
        markdown,
        recommended,
    }
}

pub fn write(report: &Report, data_dir: &Path) -> Result<()> {
    std::fs::write(data_dir.join("report.md"), &report.markdown)?;
    std::fs::write(
        data_dir.join("recommended.json"),
        serde_json::to_string_pretty(&report.recommended)?,
    )?;
    Ok(())
}

fn latest_latency(rows: &[crate::ledger::SongRow]) -> LatencySummary {
    rows.iter()
        .rev()
        .find(|row| row.latency.samples > 0)
        .map(|row| row.latency)
        .unwrap_or_default()
}

fn mean_of(values: impl Iterator<Item = f64>) -> f64 {
    let mut sum = 0.0;
    let mut count = 0;
    for value in values {
        sum += value;
        count += 1;
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

fn shorten(value: &Value) -> String {
    let text = value.to_string();
    if text.len() > 18 {
        format!("{}...", &text[..15])
    } else {
        text
    }
}
