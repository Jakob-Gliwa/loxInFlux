use crate::{
    config::Config,
    controls::{self, Controls},
};
use anyhow::{Context, Result, bail};
use loxwebsocket::{LoxClient, LoxHandler};
use std::time::Instant;

/// Answered with the date the structure file was last modified. That value is
/// also LoxAPP3.json's `lastModified`, so either identifies the loaded version.
pub const VERSION_COMMAND: &str = loxwebsocket::client::CMD_STRUCTURE_VERSION;
pub fn version_response(data: &[u8]) -> Result<String> {
    let json: serde_json::Value = serde_json::from_slice(data)?;
    let ll = json.get("LL").context("Missing LL version response")?;
    check_status(ll)?;
    ll["value"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .context("Missing configuration version")
}
fn app_version(json: &[u8]) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct App {
        #[serde(rename = "lastModified")]
        last_modified: String,
    }
    serde_json::from_slice::<App>(json)
        .map(|app| app.last_modified)
        .context("LoxAPP3.json lacks lastModified; check access rights")
}
pub struct Loader {
    config: Config,
    version: Option<String>,
}
impl Loader {
    pub fn new(config: &Config) -> Self {
        Self {
            config: config.clone(),
            version: None,
        }
    }
    /// The configuration version currently loaded, if any.
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }
    /// Downloads and parses the configuration unless `remote`, the
    /// Miniserver's current configuration version, is already loaded. An
    /// unknown version always reloads. The configuration is kept in memory
    /// only: it contains the complete Miniserver program, including users and
    /// credentials.
    pub async fn load_version<H: LoxHandler>(
        &mut self,
        client: &LoxClient<H>,
        remote: Option<String>,
    ) -> Result<Option<Controls>> {
        if remote.is_some() && remote == self.version {
            return Ok(None);
        }
        let started = Instant::now();
        // loxwebsocket picks the newest deployment in /prog, downloads it over
        // HTTP(S) authenticated with a one-time hash of the session's token (the
        // password never goes over the wire; TLS settings are the WebSocket's) and
        // unpacks the LoxCC container, bare or zipped.
        let xml = client
            .config_xml()
            .await
            .context("Configuration download; check full-access permissions")?;
        tracing::debug!(bytes = xml.len(), "Downloaded configuration");
        let (version, source) = match remote {
            Some(version) => (version, "version check"),
            None => {
                let app = client
                    .structure_file()
                    .await
                    .context("Downloading LoxAPP3.json")?;
                (app_version(&app)?, "LoxAPP3.json")
            }
        };
        let config = self.config.clone();
        let controls =
            tokio::task::spawn_blocking(move || controls::parse(&xml, &config)).await??;
        tracing::debug!(
            version,
            version_source = source,
            duration_s = %format_args!("{:.2}", started.elapsed().as_secs_f64()),
            "Parsed configuration"
        );
        self.version = Some(version);
        Ok(Some(controls))
    }
}

pub fn check_status(ll: &serde_json::Value) -> Result<()> {
    check_code(ll.get("Code").or_else(|| ll.get("code")))
}
pub(crate) fn check_code(code: Option<&serde_json::Value>) -> Result<()> {
    match code {
        Some(serde_json::Value::String(s)) if s == "200" => Ok(()),
        Some(serde_json::Value::Number(n)) if n.as_u64() == Some(200) => Ok(()),
        Some(c) => bail!("Miniserver LL status {c}"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_come_from_the_ll_value_or_last_modified() {
        let ok = br#"{"LL":{"control":"dev/sps/LoxAPPversion3","value":"2026-01-04 12:14:55","Code":"200"}}"#;
        assert_eq!(version_response(ok).unwrap(), "2026-01-04 12:14:55");
        for bad in [
            br#"{"LL":{"value":"2026-01-04 12:14:55","Code":"403"}}"#.as_slice(),
            br#"{"LL":{"value":"","Code":"200"}}"#,
            br#"{"value":"x"}"#,
        ] {
            assert!(version_response(bad).is_err());
        }
        let app = br#"{"lastModified":"2026-01-04 12:14:55","msInfo":{},"controls":{"a":[1,2]}}"#;
        assert_eq!(app_version(app).unwrap(), "2026-01-04 12:14:55");
        assert!(app_version(br#"{"controls":{}}"#).is_err());
        assert!(app_version(br#"{"lastModified":1}"#).is_err());
    }
    #[test]
    fn http_200_does_not_hide_ll_errors() {
        for code in [serde_json::json!("403"), serde_json::json!(403)] {
            assert!(check_status(&serde_json::json!({"Code":code})).is_err());
        }
    }
}
