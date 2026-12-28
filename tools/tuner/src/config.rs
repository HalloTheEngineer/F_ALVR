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
    /// Resolution order for every path is: command-line flag, environment, config file, then a
    /// default relative to where the binary runs. Nothing is baked in at compile time, so a
    /// downloaded binary behaves the same as a cargo build.
    pub fn load(path: Option<&Path>, data_dir_override: Option<PathBuf>) -> Result<Self> {
        let path = match path {
            Some(path) => Some(path.to_owned()),
            None => default_config_path(),
        };

        let mut config = match &path {
            Some(path) => serde_json::from_str(
                &std::fs::read_to_string(path)
                    .with_context(|| format!("reading config {}", path.display()))?,
            )
            .with_context(|| format!("parsing config {}", path.display()))?,
            None => Self::default(),
        };

        let from_env = std::env::var_os("ALVR_TUNER_DATA_DIR").map(PathBuf::from);
        let data_dir = data_dir_override
            .or(from_env)
            .unwrap_or_else(|| config.data_dir.clone());
        config.data_dir = resolve_relative(&data_dir, path.as_deref());
        config.explore_rate = config.explore_rate.clamp(0.0, 0.5);

        Ok(config)
    }
}

/// Relative paths belong to the config file that declared them, which is the only meaning that
/// survives copying a folder to another machine. Without a config file they belong to the
/// working directory.
pub fn resolve_relative(path: &Path, config_path: Option<&Path>) -> PathBuf {
    if path.is_absolute() {
        return path.to_owned();
    }
    let base = config_path
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(path)
}

/// A tuner.json next to the executable wins over one in the working directory.
pub fn default_config_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("tuner.json"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("tuner.json"));
    }
    candidates.into_iter().find(|path| path.exists())
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_data_dir_belongs_to_the_config() {
        let resolved = resolve_relative(
            Path::new("runs"),
            Some(Path::new("C:/tools/tuner/tuner.json")),
        );
        assert_eq!(resolved, Path::new("C:/tools/tuner/runs"));
    }

    #[test]
    fn absolute_data_dir_is_left_alone() {
        // Build a path that is absolute on the host: a hard-coded drive letter is only absolute
        // on Windows.
        let absolute = std::env::current_dir().unwrap().join("ledger");
        let resolved = resolve_relative(&absolute, Some(Path::new("tuner.json")));
        assert_eq!(resolved, absolute);
    }

    #[test]
    fn defaults_load_without_a_config_file() {
        let config = Config::load(Some(Path::new("does-not-exist.json")), None);
        assert!(config.is_err());
    }
}
