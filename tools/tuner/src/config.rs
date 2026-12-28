use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Path to ALVR's session.json. Discovered automatically when unset.
    pub alvr_config: Option<PathBuf>,
    /// Directory to scan for BeatLeader replays. Discovered automatically when unset.
    pub replay_dir: Option<PathBuf>,
    /// Where the ledger, state and reports are written.
    pub data_dir: PathBuf,
    /// Fraction of songs that run the challenger instead of the champion.
    pub explore_rate: f64,
    /// Minimum songs per arm before a challenger can be promoted or rejected.
    pub min_songs_per_arm: usize,
    /// Songs after which an undecided challenger is dropped as inconclusive.
    pub max_challenger_songs: usize,
    /// Minimum mean reward difference that counts as an effect.
    pub noise_floor: f64,
    /// Only apply settings within this many seconds after a song ended.
    pub apply_window_s: u64,
    /// Really write settings to ALVR (otherwise dry run).
    pub apply: bool,
    /// Optional BSDataPuller websocket. Used to suppress applies mid-song.
    pub bsdatapuller_url: Option<String>,
    /// Optional state file written by the alvr-tuner Beat Saber plugin.
    pub plugin_state: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            alvr_config: None,
            replay_dir: None,
            data_dir: PathBuf::from("runs"),
            explore_rate: 0.25,
            min_songs_per_arm: 8,
            max_challenger_songs: 24,
            noise_floor: 0.01,
            apply_window_s: 25,
            apply: false,
            bsdatapuller_url: Some("ws://127.0.0.1:2946/BSDataPuller/LiveData".into()),
            plugin_state: None,
        }
    }
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = match path {
            Some(path) => Some(path.to_owned()),
            None => {
                let default = default_config_path();
                default.exists().then_some(default)
            }
        };

        let mut config = match &path {
            Some(path) => serde_json::from_str(
                &std::fs::read_to_string(path)
                    .with_context(|| format!("reading config {}", path.display()))?,
            )
            .with_context(|| format!("parsing config {}", path.display()))?,
            None => Self::default(),
        };

        if let Some(dir) = std::env::var_os("ALVR_TUNER_DATA_DIR") {
            config.data_dir = dir.into();
        }
        if !config.data_dir.is_absolute() {
            config.data_dir = config_dir().join(&config.data_dir);
        }
        config.explore_rate = config.explore_rate.clamp(0.0, 0.5);

        Ok(config)
    }
}

pub fn config_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn default_config_path() -> PathBuf {
    config_dir().join("tuner.json")
}

/// BeatLeader keeps replays under UserData/BeatLeader/Replays in the game folder.
pub fn discover_replay_dir() -> Option<PathBuf> {
    let mut roots = Vec::new();
    for var in ["BEAT_SABER_DIR", "BeatSaberDir"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir));
        }
    }
    if cfg!(windows) {
        for drive in "CDEFGH".chars() {
            roots.push(PathBuf::from(format!(
                "{drive}:\\Program Files (x86)\\Steam\\steamapps\\common\\Beat Saber"
            )));
            roots.push(PathBuf::from(format!(
                "{drive}:\\Program Files\\Steam\\steamapps\\common\\Beat Saber"
            )));
            roots.push(PathBuf::from(format!(
                "{drive}:\\SteamLibrary\\steamapps\\common\\Beat Saber"
            )));
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        roots.push(home.join(".steam/steam/steamapps/common/Beat Saber"));
        roots.push(home.join(".local/share/Steam/steamapps/common/Beat Saber"));
    }

    roots
        .into_iter()
        .map(|root| root.join("UserData/BeatLeader/Replays"))
        .find(|dir| dir.is_dir())
}
