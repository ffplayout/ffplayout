use std::{
    env, fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};

use serde::{Deserialize, Serialize};

use crate::middleware::client_ip::TrustedProxy;

const FILE_NAME: &str = "ffplayout.toml";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostConfig {
    #[serde(skip)]
    pub source: Option<PathBuf>,
    pub server: Server,
    pub database: Database,
    pub logging: Logging,
    pub moq: Moq,
    pub runtime: Runtime,
    pub diagnostics: Diagnostics,
    pub devices: Devices,
    pub uploads: Uploads,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    pub listen: Option<SocketAddr>,
    pub trusted_proxies: Vec<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Database {
    pub backend: DatabaseBackend,
    pub path: Option<PathBuf>,
    pub url: Option<String>,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Database")
            .field("backend", &self.backend)
            .field("path", &self.path)
            .field("url", &self.url.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseBackend {
    #[default]
    Sqlite,
    Postgres,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Logging {
    pub level: Option<String>,
    pub to_console: Option<bool>,
    pub backup_count: Option<usize>,
    pub timestamp: Option<bool>,
    pub directory: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Moq {
    pub bind: Option<SocketAddr>,
    pub public_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Runtime {
    pub max_blocking_threads: Option<std::num::NonZeroUsize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Diagnostics {
    pub process: Option<bool>,
    pub timing: Option<bool>,
    pub processing_bench_interval: Option<std::num::NonZeroU64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Devices {
    pub ndi_library: Option<PathBuf>,
    pub decklink_library: Option<PathBuf>,
}

const BYTES_PER_MIB: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Uploads {
    max_file_size_mib: std::num::NonZeroU64,
}

impl Default for Uploads {
    fn default() -> Self {
        Self {
            max_file_size_mib: std::num::NonZeroU64::new(4096).unwrap(),
        }
    }
}

impl Uploads {
    pub fn max_file_size_bytes(self) -> u64 {
        self.max_file_size_mib.get().saturating_mul(BYTES_PER_MIB)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub media: MediaPermissions,
    pub playlists: PlaylistPermissions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MediaPermissions {
    pub upload: bool,
    pub delete: bool,
    pub r#move: bool,
    pub create_directory: bool,
}

impl Default for MediaPermissions {
    fn default() -> Self {
        Self {
            upload: true,
            delete: true,
            r#move: true,
            create_directory: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaylistPermissions {
    pub write: bool,
    pub update: bool,
    pub delete: bool,
}

impl Default for PlaylistPermissions {
    fn default() -> Self {
        Self {
            write: true,
            update: true,
            delete: true,
        }
    }
}

impl HostConfig {
    pub fn load(explicit: Option<&Path>) -> Result<Self, String> {
        if let Some(path) = explicit {
            return Self::load_candidates([(path.to_owned(), true)]);
        }

        let system = PathBuf::from("/etc/ffplayout").join(FILE_NAME);
        let executable = env::current_exe()
            .ok()
            .map(|path| path.with_file_name(FILE_NAME));
        let current = PathBuf::from(FILE_NAME);

        Self::load_candidates(
            [Some(system), executable, Some(current)]
                .into_iter()
                .flatten()
                .map(|path| (path, false)),
        )
    }

    fn load_candidates(
        candidates: impl IntoIterator<Item = (PathBuf, bool)>,
    ) -> Result<Self, String> {
        for (path, required) in candidates {
            match fs::read_to_string(&path) {
                Ok(data) => {
                    let mut config = Self::parse(&data)
                        .map_err(|error| format!("{}: {error}", path.display()))?;

                    config.source = Some(
                        env::current_dir()
                            .map_err(|error| error.to_string())?
                            .join(path),
                    );

                    return Ok(config);
                }
                Err(error) if !required && error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        }

        Ok(Self::default())
    }

    fn parse(data: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(data).map_err(|error| error.message().to_owned())?;

        for proxy in &config.server.trusted_proxies {
            TrustedProxy::parse(proxy)?;
        }

        if let Some(level) = &config.logging.level
            && !matches!(
                level.to_ascii_lowercase().as_str(),
                "trace" | "debug" | "info" | "warn" | "error" | "off"
            )
        {
            return Err("invalid logging.level".into());
        }

        if config
            .database
            .path
            .as_ref()
            .is_some_and(|p| p.as_os_str().is_empty())
            || config
                .logging
                .directory
                .as_ref()
                .is_some_and(|p| p.trim().is_empty())
        {
            return Err("database.path and logging.directory must not be empty".into());
        }

        match (&config.database.backend, &config.database.url) {
            (DatabaseBackend::Sqlite, Some(_)) => {
                return Err("database.url requires database.backend = \"postgres\"".into());
            }
            (DatabaseBackend::Postgres, Some(url))
                if config.database.path.is_none()
                    && url::Url::parse(url)
                        .is_ok_and(|url| matches!(url.scheme(), "postgres" | "postgresql"))
                    && url.parse::<sqlx::postgres::PgConnectOptions>().is_ok() => {}
            (DatabaseBackend::Postgres, _) => {
                return Err("PostgreSQL requires a valid database.url and no database.path".into());
            }
            _ => {}
        }

        for path in [
            &config.devices.ndi_library,
            &config.devices.decklink_library,
        ]
        .into_iter()
        .flatten()
        {
            if !path.is_absolute() {
                return Err("device library paths must be absolute".into());
            }
        }

        if let Some(url) = &config.moq.public_url {
            validate_moq_url(url)?;
        }

        if config.uploads.max_file_size_mib.get() > u64::MAX / BYTES_PER_MIB {
            return Err("uploads.max_file_size_mib is too large".into());
        }

        Ok(config)
    }
}

fn validate_moq_url(url: &str) -> Result<(), String> {
    let url =
        reqwest::Url::parse(url).map_err(|error| format!("invalid moq.public_url: {error}"))?;

    if !matches!(url.scheme(), "https" | "http" | "wss" | "ws") || url.host().is_none() {
        return Err("moq.public_url requires an HTTP or WebSocket URL with a host".into());
    }

    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveHostConfig {
    pub uploads: Uploads,
    pub permissions: Permissions,
    pub trusted_proxies: Vec<TrustedProxy>,
    pub log_level: log::LevelFilter,
}

#[derive(Clone)]
pub struct LiveHostSettings(Arc<RwLock<Arc<LiveHostConfig>>>);

impl LiveHostSettings {
    pub fn new(config: LiveHostConfig) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(config))))
    }

    pub fn snapshot(&self) -> Arc<LiveHostConfig> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn replace(&self, config: LiveHostConfig) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(config);
    }
}

pub(crate) fn require(
    allowed: bool,
    action: &str,
) -> Result<(), crate::utils::errors::ServiceError> {
    if !allowed {
        return Err(crate::utils::errors::ServiceError::Forbidden(format!(
            "{action} is disabled by host configuration"
        )));
    }

    Ok(())
}

pub(crate) fn playlist_io_error(error: io::Error) -> crate::utils::errors::ServiceError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return crate::utils::errors::ServiceError::Forbidden(error.to_string());
    }

    error.into()
}

impl PlaylistPermissions {
    pub(crate) fn check_write(self, exists: bool) -> io::Result<()> {
        let (allowed, action) = if exists {
            (self.update, "Updating playlists")
        } else {
            (self.write, "Creating playlists")
        };

        if !allowed {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{action} is disabled by host configuration"),
            ));
        }

        Ok(())
    }

    pub(crate) fn protects_path(self, path: &str) -> bool {
        !self.unrestricted() && !path.is_empty() && !crate::player::utils::is_remote(path)
    }

    pub(crate) fn unrestricted(self) -> bool {
        self.write && self.update && self.delete
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_database_backends_without_leaking_credentials() {
        let config = HostConfig::parse(
            "[database]\nbackend = \"postgres\"\nurl = \"postgres://user:example-secret@db/ffplayout\"",
        ).unwrap();

        assert_eq!(config.database.backend, super::DatabaseBackend::Postgres);
        assert!(!format!("{config:?}").contains("example-secret"));
        assert_eq!(
            HostConfig::parse("[database]\npath = \"app.db\"")
                .unwrap()
                .database
                .backend,
            super::DatabaseBackend::Sqlite,
        );

        for invalid in [
            "[database]\nbackend = \"postgres\"",
            "[database]\nurl = \"postgres://db/ffplayout\"",
            "[database]\nbackend = \"postgres\"\nurl = \"sqlite:app.db\"",
            "[database]\nbackend = \"postgres\"\nurl = \"postgres://db/ffplayout\"\npath = \"app.db\"",
        ] {
            assert!(HostConfig::parse(invalid).is_err());
        }
    }

    #[test]
    fn packaged_template_uses_only_built_in_defaults() {
        let template = include_str!("../../../../../assets/ffplayout.toml.example");

        assert_eq!(HostConfig::parse(template).unwrap(), HostConfig::default());
    }

    #[test]
    fn configuration_uses_the_first_available_candidate() {
        let directory = tempfile::tempdir().unwrap();
        let system = directory.path().join("system.toml");
        let binary = directory.path().join("binary.toml");
        let cwd = directory.path().join("cwd.toml");

        fs::write(&binary, "[server]\nlisten = '127.0.0.1:8001'").unwrap();
        fs::write(&cwd, "[server]\nlisten = '127.0.0.1:8002'").unwrap();

        let candidates = || [&system, &binary, &cwd].map(|path| (path.clone(), false));

        assert_eq!(
            HostConfig::load_candidates(candidates())
                .unwrap()
                .server
                .listen
                .unwrap()
                .port(),
            8001
        );
        assert!(HostConfig::load_candidates([(system.clone(), true)]).is_err());

        fs::write(&system, "[server]\nunknown = 1").unwrap();

        assert!(
            HostConfig::load_candidates(candidates())
                .unwrap_err()
                .contains("unknown")
        );
    }

    #[test]
    fn upload_size_uses_mib_and_validates_the_limit() {
        let custom = HostConfig::parse("[uploads]\nmax_file_size_mib = 12288").unwrap();

        assert_eq!(
            HostConfig::parse("").unwrap().uploads.max_file_size_bytes(),
            4 * 1024 * BYTES_PER_MIB
        );
        assert_eq!(
            custom.uploads.max_file_size_bytes(),
            12 * 1024 * BYTES_PER_MIB
        );
        assert!(HostConfig::parse("[uploads]\nmax_file_size_mib = 0").is_err());
        assert!(HostConfig::parse("[uploads]\nmax_file_size_mib = -1").is_err());
        assert!(HostConfig::parse("[uploads]\nmax_file_size_mib = 17592186044416").is_err());
    }

    #[test]
    fn permission_overrides_are_independent_and_values_are_validated() {
        let settings = HostConfig::parse(
            "[permissions.media]\ndelete = false\n[permissions.playlists]\nupdate = false",
        )
        .unwrap();

        assert!(!settings.permissions.media.delete);
        assert!(settings.permissions.media.upload);
        assert!(settings.permissions.playlists.check_write(false).is_ok());
        assert!(settings.permissions.playlists.check_write(true).is_err());
        assert!(settings.permissions.playlists.delete);
        assert!(HostConfig::parse("[runtime]\nmax_blocking_threads = 0").is_err());
        assert!(HostConfig::parse("[server]\ntrusted_proxies = ['invalid']").is_err());
    }
}
