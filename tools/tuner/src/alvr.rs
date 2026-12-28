use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Client for ALVR's dashboard web API, which is what the dashboard itself uses.
pub struct Alvr {
    port: u16,
    config_path: PathBuf,
}

impl Alvr {
    pub fn discover(explicit: Option<&Path>) -> Result<Self> {
        let config_path = explicit
            .map(|path| path.to_owned())
            .or_else(discover_session_json)
            .context(
                "session.json not found: pass --alvr-config or start the ALVR dashboard once",
            )?;

        let session: Value = serde_json::from_str(
            &std::fs::read_to_string(&config_path)
                .with_context(|| format!("reading {}", config_path.display()))?,
        )
        .with_context(|| format!("parsing {}", config_path.display()))?;

        let port = session
            .pointer("/session_settings/connection/web_server_port")
            .and_then(Value::as_u64)
            .unwrap_or(8082) as u16;

        Ok(Self { port, config_path })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn events_url(&self) -> String {
        format!("ws://127.0.0.1:{}/api/events", self.port)
    }

    /// Reads the persisted session. The dashboard API only broadcasts the session over the
    /// websocket, so the file is the simplest way to verify a write.
    pub fn session(&self) -> Result<Value> {
        Ok(serde_json::from_str(&std::fs::read_to_string(
            &self.config_path,
        )?)?)
    }

    pub fn settings(&self) -> Result<Value> {
        Ok(self
            .session()?
            .get("session_settings")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Writes settings values, using the same payload the dashboard sends.
    pub fn set_values(&self, values: &[(Vec<String>, Value)]) -> Result<()> {
        if values.is_empty() {
            return Ok(());
        }

        let url = format!("http://127.0.0.1:{}/api/session/values", self.port);
        ureq::post(&url)
            .set("Content-Type", "application/json")
            .set("X-ALVR", "true")
            .timeout(Duration::from_secs(10))
            .send_json(payload(values))
            .map_err(|e| anyhow::anyhow!("POST {url}: {e}"))?;

        Ok(())
    }

    /// Applies values and confirms them in the persisted session.
    pub fn apply_and_verify(&self, values: &[(Vec<String>, Value)]) -> Result<()> {
        self.set_values(values)?;
        std::thread::sleep(Duration::from_millis(300));

        let session = self.settings()?;
        for (path, expected) in values {
            let segments: Vec<&str> = path.iter().map(String::as_str).collect();
            let actual = crate::util::get_path(&session, &segments)
                .with_context(|| format!("path {} is not in the session", path.join(".")))?;
            if !crate::util::values_equal(actual, expected) {
                bail!(
                    "{} did not stick: expected {expected}, got {actual}",
                    path.join(".")
                );
            }
        }

        Ok(())
    }

    pub fn ping(&self) -> Result<()> {
        let url = format!("http://127.0.0.1:{}/api/session", self.port);
        // The endpoint broadcasts a Session event instead of returning JSON, which is what the
        // dashboard relies on. Any successful response means the server is up.
        match ureq::get(&url).call() {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(_, _)) => Ok(()),
            Err(e) => bail!("{url}: {e}"),
        }
    }
}

/// The dashboard sends one {path, value} object per setting, with each path segment tagged.
/// Kept separate so a test can pin the shape, which is the part most likely to drift.
fn payload(values: &[(Vec<String>, Value)]) -> Value {
    Value::Array(
        values
            .iter()
            .map(|(path, value)| {
                json!({
                    "path": path.iter().map(|segment| json!({ "Name": segment })).collect::<Vec<_>>(),
                    "value": value,
                })
            })
            .collect(),
    )
}

fn discover_session_json() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("ALVR_CONFIG_DIR") {
        candidates.push(PathBuf::from(dir).join("session.json"));
    }
    candidates.push(std::env::current_dir().ok()?.join("session.json"));
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            candidates.push(PathBuf::from(appdata).join("alvr/session.json"));
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".config/alvr/session.json"));
    }
    candidates.into_iter().find(|path| path.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_port_and_settings_from_session_json() {
        let dir = std::env::temp_dir().join(format!("alvr-tuner-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        std::fs::write(
            &path,
            r#"{"session_settings":{"connection":{"web_server_port":8123},"headset":{"max_prediction_ms":65}}}"#,
        )
        .unwrap();

        let alvr = Alvr::discover(Some(&path)).unwrap();
        assert_eq!(alvr.port(), 8123);
        assert_eq!(
            alvr.settings().unwrap()["headset"]["max_prediction_ms"],
            json!(65)
        );
        assert_eq!(alvr.events_url(), "ws://127.0.0.1:8123/api/events");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn payload_matches_the_dashboard_shape() {
        let values = vec![
            (
                vec!["headset".to_string(), "max_prediction_ms".to_string()],
                json!(80),
            ),
            (
                vec![
                    "headset".to_string(),
                    "controllers".to_string(),
                    "content".to_string(),
                    "input_poll_divisor".to_string(),
                ],
                json!(3),
            ),
        ];

        let payload = payload(&values);
        assert_eq!(
            payload,
            json!([
                {
                    "path": [{"Name": "headset"}, {"Name": "max_prediction_ms"}],
                    "value": 80
                },
                {
                    "path": [
                        {"Name": "headset"},
                        {"Name": "controllers"},
                        {"Name": "content"},
                        {"Name": "input_poll_divisor"}
                    ],
                    "value": 3
                }
            ])
        );
    }
}
