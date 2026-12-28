use chrono::{DateTime, Local};
use serde_json::Value;
use std::sync::mpsc::Sender;
use std::time::Duration;
use tungstenite::Message;

/// One second of aggregated latency, as shown in the dashboard graphs.
#[derive(Debug, Clone, Copy, Default)]
pub struct GraphSample {
    pub total_pipeline_s: f32,
    pub encoder_s: f32,
    pub network_s: f32,
    pub decoder_s: f32,
    pub decoder_queue_s: f32,
    pub vsync_queue_s: f32,
    pub client_fps: f32,
    pub server_fps: f32,
    pub bitrate_bps: f32,
}

#[derive(Debug, Clone)]
pub enum AlvrEvent {
    /// Full session settings, emitted by the server on every settings change.
    Session {
        at: DateTime<Local>,
        settings: Value,
    },
    Graph {
        at: DateTime<Local>,
        sample: GraphSample,
    },
    Connected,
    Disconnected(String),
}

pub fn spawn_listener(url: String, sender: Sender<AlvrEvent>) {
    std::thread::spawn(move || {
        loop {
            match tungstenite::connect(url.as_str()) {
                Ok((mut socket, _)) => {
                    sender.send(AlvrEvent::Connected).ok();
                    loop {
                        match socket.read() {
                            Ok(Message::Text(text)) => {
                                if let Some(event) = parse_event(&text)
                                    && sender.send(event).is_err()
                                {
                                    return;
                                }
                            }
                            Ok(Message::Close(_)) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    sender
                        .send(AlvrEvent::Disconnected("socket closed".into()))
                        .ok();
                }
                Err(e) => {
                    sender.send(AlvrEvent::Disconnected(e.to_string())).ok();
                }
            }

            // The dashboard may not be running yet. Retry quietly.
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn parse_event(text: &str) -> Option<AlvrEvent> {
    let value: Value = serde_json::from_str(text).ok()?;
    let event_type = value.get("event_type")?;
    let id = event_type.get("id")?.as_str()?;
    let data = event_type.get("data")?;
    // Event timestamps are only time-of-day strings, so the receive time is authoritative.
    let at = Local::now();

    match id {
        "Session" => Some(AlvrEvent::Session {
            at,
            settings: data.get("session_settings")?.clone(),
        }),
        "GraphStatistics" => Some(AlvrEvent::Graph {
            at,
            sample: GraphSample {
                total_pipeline_s: get_f32(data, "total_pipeline_latency_s"),
                encoder_s: get_f32(data, "encoder_s"),
                network_s: get_f32(data, "network_s"),
                decoder_s: get_f32(data, "decoder_s"),
                decoder_queue_s: get_f32(data, "decoder_queue_s"),
                vsync_queue_s: get_f32(data, "vsync_queue_s"),
                client_fps: get_f32(data, "client_fps"),
                server_fps: get_f32(data, "server_fps"),
                bitrate_bps: get_f32(data, "bitrate_bps"),
            },
        }),
        _ => None,
    }
}

fn get_f32(value: &Value, key: &str) -> f32 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0) as f32
}

/// Settings timeline: the server emits the whole session on every change, which is a precise
/// record of what was active during any song.
#[derive(Debug, Default)]
pub struct Timeline {
    entries: Vec<(DateTime<Local>, Value)>,
}

impl Timeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, at: DateTime<Local>, settings: Value) {
        if let Some((_, last)) = self.entries.last()
            && *last == settings
        {
            return;
        }
        self.entries.push((at, settings));
        // A session only needs the recent history for correlating songs.
        if self.entries.len() > 2000 {
            self.entries.drain(..500);
        }
    }

    /// Settings in effect at an instant. Returns None if the timeline starts after it, so a song
    /// that began before the tuner did is never attributed to the wrong settings.
    pub fn at(&self, instant: DateTime<Local>) -> Option<&Value> {
        self.entries
            .iter()
            .rev()
            .find(|(at, _)| *at <= instant)
            .map(|(_, settings)| settings)
    }
}

/// Keeps the last N seconds of graph samples and summarises the window of a song.
#[derive(Debug, Default)]
pub struct LatencyHistory {
    samples: Vec<(DateTime<Local>, GraphSample)>,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct LatencySummary {
    pub total_p50_ms: f32,
    pub total_p95_ms: f32,
    pub decoder_mean_ms: f32,
    pub decoder_queue_mean_ms: f32,
    pub network_mean_ms: f32,
    pub vsync_queue_mean_ms: f32,
    pub encoder_mean_ms: f32,
    pub client_fps_mean: f32,
    pub server_fps_mean: f32,
    pub bitrate_mbps_mean: f32,
    pub samples: usize,
}

impl LatencyHistory {
    pub fn push(&mut self, at: DateTime<Local>, sample: GraphSample) {
        self.samples.push((at, sample));
        let cutoff = at - chrono::Duration::seconds(600);
        while self.samples.first().is_some_and(|(t, _)| *t < cutoff) {
            self.samples.remove(0);
        }
    }

    pub fn summary(&self, from: DateTime<Local>, to: DateTime<Local>) -> LatencySummary {
        let window: Vec<&GraphSample> = self
            .samples
            .iter()
            .filter(|(at, _)| *at >= from && *at <= to)
            .map(|(_, sample)| sample)
            .collect();
        if window.is_empty() {
            return LatencySummary::default();
        }

        let mut totals: Vec<f64> = window
            .iter()
            .map(|s| s.total_pipeline_s as f64 * 1000.0)
            .collect();
        let total_p50_ms = crate::util::quantile(&mut totals, 0.5) as f32;
        let total_p95_ms = crate::util::quantile(&mut totals, 0.95) as f32;

        LatencySummary {
            total_p50_ms,
            total_p95_ms,
            decoder_mean_ms: mean_f32(window.iter().map(|s| s.decoder_s * 1000.0)),
            decoder_queue_mean_ms: mean_f32(window.iter().map(|s| s.decoder_queue_s * 1000.0)),
            network_mean_ms: mean_f32(window.iter().map(|s| s.network_s * 1000.0)),
            vsync_queue_mean_ms: mean_f32(window.iter().map(|s| s.vsync_queue_s * 1000.0)),
            encoder_mean_ms: mean_f32(window.iter().map(|s| s.encoder_s * 1000.0)),
            client_fps_mean: mean_f32(window.iter().map(|s| s.client_fps)),
            server_fps_mean: mean_f32(window.iter().map(|s| s.server_fps)),
            bitrate_mbps_mean: mean_f32(window.iter().map(|s| s.bitrate_bps / 1_000_000.0)),
            samples: window.len(),
        }
    }
}

fn mean_f32(values: impl Iterator<Item = f32>) -> f32 {
    let mut sum = 0.0;
    let mut count = 0;
    for value in values {
        sum += value;
        count += 1;
    }
    if count == 0 { 0.0 } else { sum / count as f32 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_graph_event() {
        let text = json!({
            "timestamp": "12:00:00.000",
            "event_type": {
                "id": "GraphStatistics",
                "data": { "total_pipeline_latency_s": 0.036, "decoder_s": 0.0065 }
            }
        })
        .to_string();

        match parse_event(&text).unwrap() {
            AlvrEvent::Graph { sample, .. } => {
                assert!((sample.total_pipeline_s - 0.036).abs() < 1e-6);
                assert!((sample.decoder_s - 0.0065).abs() < 1e-6);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn timeline_uses_last_entry_before_instant() {
        let mut timeline = Timeline::new();
        let now = Local::now();
        timeline.push(now - chrono::Duration::seconds(10), json!({"a": 1}));
        timeline.push(now - chrono::Duration::seconds(5), json!({"a": 2}));

        assert_eq!(
            timeline.at(now - chrono::Duration::seconds(7)).unwrap(),
            &json!({"a": 1})
        );
        assert_eq!(timeline.at(now).unwrap(), &json!({"a": 2}));
    }
}
