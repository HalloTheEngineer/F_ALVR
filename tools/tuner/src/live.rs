use serde_json::Value;
use std::sync::mpsc::Sender;
use std::time::Duration;
use tungstenite::Message;

/// Whether a song is currently loaded. Beat Saber cannot be trusted to be in a menu just
/// because a replay was written: the player may already have started the next song.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelState {
    InLevel,
    NotInLevel,
    Unknown,
}

#[derive(Debug, Clone)]
pub enum LiveEvent {
    State(LevelState),
    Connected,
    Disconnected,
}

/// Reads the state file written by the alvr-tuner plugin (tools/bsplugin).
/// The plugin is optional; its only job is telling the tuner whether a song is loaded.
pub fn read_plugin_state(path: &std::path::Path) -> Option<LevelState> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let in_level = value.get("in_level")?.as_bool()?;
    Some(if in_level {
        LevelState::InLevel
    } else {
        LevelState::NotInLevel
    })
}

/// Consumes BSDataPuller's LiveData socket. The mod is optional: without it the tuner falls back
/// to the replay-write window, which is coarser but still safe because applies are only allowed
/// shortly after a replay appears.
pub fn spawn_listener(url: String, sender: Sender<LiveEvent>) {
    std::thread::spawn(move || {
        loop {
            match tungstenite::connect(url.as_str()) {
                Ok((mut socket, _)) => {
                    sender.send(LiveEvent::Connected).ok();
                    loop {
                        match socket.read() {
                            Ok(Message::Text(text)) => {
                                if let Some(state) = parse_state(&text)
                                    && sender.send(LiveEvent::State(state)).is_err()
                                {
                                    return;
                                }
                            }
                            Ok(Message::Close(_)) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    sender.send(LiveEvent::Disconnected).ok();
                }
                Err(_) => {
                    sender.send(LiveEvent::Disconnected).ok();
                }
            }

            std::thread::sleep(Duration::from_secs(5));
        }
    });
}

/// BSDataPuller's payload has changed shape across versions, so probe the known keys instead of
/// binding to one schema.
fn parse_state(text: &str) -> Option<LevelState> {
    let value: Value = serde_json::from_str(text).ok()?;
    for key in ["InLevel", "InLevelPlugin", "LevelInProgress"] {
        if let Some(in_level) = value.get(key).and_then(Value::as_bool) {
            return Some(if in_level {
                LevelState::InLevel
            } else {
                LevelState::NotInLevel
            });
        }
    }
    // Some versions nest the live data.
    for key in ["LiveData", "Data", "data"] {
        if let Some(in_level) = value
            .get(key)
            .and_then(|inner| inner.get("InLevel"))
            .and_then(Value::as_bool)
        {
            return Some(if in_level {
                LevelState::InLevel
            } else {
                LevelState::NotInLevel
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_in_level_flag() {
        assert_eq!(
            parse_state(r#"{"InLevel": true}"#),
            Some(LevelState::InLevel)
        );
        assert_eq!(
            parse_state(r#"{"InLevel": false}"#),
            Some(LevelState::NotInLevel)
        );
        assert_eq!(parse_state(r#"{"something": 1}"#), None);
    }
}
