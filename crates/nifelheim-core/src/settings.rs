//! Application settings that live next to the database (`settings.json` in the data directory).
//!
//! Holds the permanent permission to download models from a source. Default off, so
//! nothing leaves the machine without a decision (`NFR-08`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Core, CoreError};
use nifelheim_engine::Engine;

const SETTINGS_FILE: &str = "settings.json";

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    /// Sources (scheme, host and port of the download base URL) models may be fetched from
    /// without asking again.
    #[serde(default)]
    download_sources: BTreeMap<String, bool>,
    /// Lifts of the lock of approved parts one agent client may make per hour (ADR 0021);
    /// `None`: the default of 20. Only a person changes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unlock_limit_per_hour: Option<u32>,
}

/// Scheme, host and port of a URL: the unit the download permission is given for.
pub fn source_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(("", url), |(s, r)| (s, r));
    let host = rest.1.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    format!(
        "{}://{}",
        rest.0.to_ascii_lowercase(),
        host.to_ascii_lowercase()
    )
}

impl<E: Engine + 'static> Core<E> {
    /// The source model downloads of this core come from.
    pub fn model_source(&self) -> String {
        source_of(&self.inner.config.model_base_url)
    }

    fn settings_path(&self) -> std::path::PathBuf {
        self.inner.data_dir().join(SETTINGS_FILE)
    }

    fn read_settings(&self) -> Result<Settings, CoreError> {
        match std::fs::read(self.settings_path()) {
            Ok(b) => serde_json::from_slice(&b).map_err(|_| CoreError::InvalidInput("settings")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether models may be fetched from `source` without asking (default: no).
    pub async fn download_permitted(&self, source: &str) -> Result<bool, CoreError> {
        let _guard = self.inner.settings_lock.lock().await;
        Ok(self
            .read_settings()?
            .download_sources
            .get(source)
            .copied()
            .unwrap_or(false))
    }

    /// Lifts of the lock of approved parts one agent client may make per hour.
    pub async fn unlock_limit(&self) -> Result<u32, CoreError> {
        let _guard = self.inner.settings_lock.lock().await;
        Ok(self
            .read_settings()?
            .unlock_limit_per_hour
            .unwrap_or(crate::locks::DEFAULT_UNLOCK_LIMIT))
    }

    /// Changes the rate limit of lock lifts (`0`: agents may not lift the lock at all). Only a
    /// person may (`setting_requires_human`).
    pub async fn set_unlock_limit(
        &self,
        limit: u32,
        actor: &crate::locks::Actor,
    ) -> Result<(), CoreError> {
        actor.require_human("setting")?;
        let _guard = self.inner.settings_lock.lock().await;
        let mut settings = self.read_settings()?;
        settings.unlock_limit_per_hour = Some(limit);
        let mut json = serde_json::to_vec_pretty(&settings)
            .map_err(|_| CoreError::InvalidInput("settings"))?;
        json.push(b'\n');
        nifelheim_project::write_atomic(&self.settings_path(), &json)?;
        Ok(())
    }

    /// Grants or withdraws the permanent permission for `source`.
    pub async fn set_download_permission(
        &self,
        source: &str,
        allow: bool,
    ) -> Result<(), CoreError> {
        if !source.contains("://") || source.len() > 256 {
            return Err(CoreError::InvalidInput("download source"));
        }
        let _guard = self.inner.settings_lock.lock().await;
        let mut settings = self.read_settings()?;
        if allow {
            settings.download_sources.insert(source.to_owned(), true);
        } else {
            settings.download_sources.remove(source);
        }
        let mut json = serde_json::to_vec_pretty(&settings)
            .map_err(|_| CoreError::InvalidInput("settings"))?;
        json.push(b'\n');
        nifelheim_project::write_atomic(&self.settings_path(), &json)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::source_of;

    #[test]
    fn the_source_is_scheme_host_and_port() {
        assert_eq!(
            source_of("https://HuggingFace.co/a/b"),
            "https://huggingface.co"
        );
        assert_eq!(
            source_of("http://127.0.0.1:8080/x?y=1"),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            source_of("https://user:pw@host.example/p"),
            "https://host.example"
        );
    }
}
