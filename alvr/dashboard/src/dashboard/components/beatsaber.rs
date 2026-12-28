use super::{NestingInfo, SettingControl};
use crate::dashboard::ServerRequest;
use alvr_session::{SessionSettings, Settings};
use eframe::egui::{Grid, ScrollArea, Ui};
#[cfg(target_arch = "wasm32")]
use instant::Instant;
use serde_json as json;
use settings_schema::{SchemaEntry, SchemaNode};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

const DATA_UPDATE_INTERVAL: Duration = Duration::from_secs(1);
const MIN_COLUMN_SIZE: f32 = 300.0;

// Only the settings that matter for Beat Saber. Everything else (tracking beyond the head and
// controllers, microphone, post-processing, ...) is removed from the schema shown by this tab.
// Every path here must exist in the settings schema; the test below checks it.
const BEAT_SABER_SETTINGS: &[&str] = &[
    // Video
    "video.preferred_fps",
    "video.preferred_codec",
    "video.bitrate",
    "video.max_buffering_frames",
    "video.foveated_encoding",
    "video.clientside_foveation",
    "video.transcoding_view_resolution",
    "video.emulated_headset_view_resolution",
    "video.force_software_decoder",
    "video.encoder_config.quality_preset",
    "video.encoder_config.rate_control_mode",
    "video.encoder_config.use_10bit",
    "video.encoder_config.hdr",
    "video.encoder_config.nvenc.quality_preset",
    "video.encoder_config.amf.enable_hmqb",
    "video.encoder_config.amf.enable_pre_analysis",
    "video.encoder_config.amf.use_preproc",
    // Headset
    "headset.recentering_mode",
    "headset.emulation_mode",
    "headset.performance_level",
    "headset.max_prediction_ms",
    // Controllers
    "headset.controllers.tracked",
    "headset.controllers.steamvr_pipeline_frames",
    "headset.controllers.prediction_mode",
    "headset.controllers.sample_interpolation",
    "headset.controllers.input_poll_divisor",
    "headset.controllers.saber_resistance",
    "headset.controllers.haptics",
    "headset.controllers.linear_velocity_cutoff",
    "headset.controllers.angular_velocity_cutoff",
    "headset.controllers.left_controller_position_offset",
    "headset.controllers.left_controller_rotation_offset",
    // Connection
    "connection.preferred_stream_transports.video",
    "connection.preferred_stream_transports.tracking",
    "connection.packet_size",
    "connection.dscp",
    "connection.server_buffer_config",
    "connection.client_buffer_config",
    "connection.minimum_idr_interval_ms",
    "connection.avoid_video_glitching",
];

fn join_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

fn is_allowed(path: &str) -> bool {
    BEAT_SABER_SETTINGS.contains(&path)
        || BEAT_SABER_SETTINGS.iter().any(|allowed| {
            allowed.len() > path.len()
                && allowed.starts_with(path)
                && allowed.as_bytes()[path.len()] == b'.'
        })
}

fn prune_section(entries: &mut Vec<SchemaEntry<SchemaNode>>, prefix: &str) {
    let mut kept = Vec::with_capacity(entries.len());

    for mut entry in entries.drain(..) {
        let path = join_path(prefix, &entry.name);
        if !is_allowed(&path) {
            continue;
        }

        prune_node(&mut entry.content, &path);

        // Drop groups that lost all their children
        if let SchemaNode::Section { entries, .. } = &entry.content
            && entries.is_empty()
        {
            continue;
        }

        kept.push(entry);
    }

    *entries = kept;
}

fn prune_node(node: &mut SchemaNode, path: &str) {
    match node {
        SchemaNode::Section { entries, .. } => prune_section(entries, path),
        SchemaNode::Optional { content, .. } | SchemaNode::Switch { content, .. } => {
            prune_node(content, path);
        }
        SchemaNode::Choice { variants, .. } => {
            for variant in variants.iter_mut() {
                if let Some(content) = &mut variant.content {
                    prune_node(content, path);
                }
            }
        }
        _ => (),
    }
}

pub struct BeatSaberTab {
    root_control: SettingControl,
    session_settings_json: Option<json::Value>,
    last_update_instant: Instant,
}

impl BeatSaberTab {
    pub fn new() -> Self {
        let mut schema = Settings::schema(alvr_session::session_settings_default());

        prune_node(&mut schema, "");

        let nesting_info = NestingInfo {
            path: vec!["session_settings".into()],
            indentation_level: 0,
        };

        Self {
            root_control: SettingControl::new(nesting_info, schema),
            session_settings_json: None,
            last_update_instant: Instant::now(),
        }
    }

    pub fn update_session(&mut self, session_settings: &SessionSettings) {
        self.session_settings_json = Some(json::to_value(session_settings).unwrap());
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Vec<ServerRequest> {
        let mut requests = vec![];

        let now = Instant::now();
        if now > self.last_update_instant + DATA_UPDATE_INTERVAL {
            if self.session_settings_json.is_none() {
                requests.push(ServerRequest::GetSession);
            }

            self.last_update_instant = now;
        }

        let mut path_value_pairs = vec![];

        ScrollArea::new([false, true])
            .id_salt("beat_saber_scroll")
            .show(ui, |ui| {
                Grid::new("beat_saber_grid")
                    .striped(true)
                    .num_columns(2)
                    .min_col_width(MIN_COLUMN_SIZE)
                    .show(ui, |ui| {
                        if let Some(session_settings) = &mut self.session_settings_json
                            && let Some(response) =
                                self.root_control.ui(ui, session_settings, false)
                        {
                            path_value_pairs.push(response);
                        }

                        ui.end_row();
                    })
            });

        if !path_value_pairs.is_empty() {
            requests.push(ServerRequest::SetSessionValues(path_value_pairs));
        }

        requests
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(entries: &'a [SchemaEntry<SchemaNode>], path: &str) -> Option<&'a SchemaNode> {
        let (head, tail) = match path.split_once('.') {
            Some((head, tail)) => (head, Some(tail)),
            None => (path, None),
        };

        let entry = entries.iter().find(|entry| entry.name == head)?;

        match (tail, &entry.content) {
            (None, _) => Some(&entry.content),
            (Some(tail), SchemaNode::Section { entries, .. }) => find(entries, tail),
            (Some(tail), SchemaNode::Optional { content, .. })
            | (Some(tail), SchemaNode::Switch { content, .. }) => match content.as_ref() {
                SchemaNode::Section { entries, .. } => find(entries, tail),
                _ => None,
            },
            _ => None,
        }
    }

    #[test]
    fn allowlist_paths_exist() {
        let schema = Settings::schema(alvr_session::session_settings_default());
        let SchemaNode::Section { entries, .. } = &schema else {
            panic!("settings schema root is not a section")
        };

        for path in BEAT_SABER_SETTINGS {
            assert!(find(entries, path).is_some(), "unknown setting path {path}");
        }
    }
}
