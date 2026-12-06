// TODO: Remove this one-release migration, its CLI entry point and the package
// hooks once the release introducing ffplayout.toml has shipped.
use std::{
    collections::HashMap,
    fs, io,
    io::Write,
    net::SocketAddr,
    os::unix::fs::{PermissionsExt, fchown},
    path::Path,
    str::FromStr,
};

use clap::{
    CommandFactory, FromArgMatches,
    builder::{BoolishValueParser, TypedValueParser},
};
use serde::Deserialize;

use crate::utils::args_parse::Args;

use super::HostConfig;

#[derive(Deserialize)]
struct Property<T> {
    data: T,
}

struct Migration {
    config: String,
    listen_drop_in: Option<String>,
}

const LEGACY_LISTEN: &str = "0.0.0.0:8787";
const CONFIG_TEMPLATE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/ffplayout.toml.example"
));

fn nul_separated(data: &str) -> impl Iterator<Item = &str> {
    data.split_terminator('\0')
}

fn unit_arguments(json: &str) -> Result<Option<Vec<String>>, String> {
    // ExecStart is an array of structs. The executable and argv come first;
    // timestamps and process status are irrelevant here.
    let property: Property<Vec<Vec<serde_json::Value>>> =
        serde_json::from_str(json).map_err(|_| "Could not read the previous ExecStart")?;
    let [command] = property.data.as_slice() else {
        return Ok(None);
    };

    if command.first().and_then(serde_json::Value::as_str) != Some("/usr/bin/ffplayout") {
        return Ok(None);
    }

    command
        .get(1)
        .and_then(serde_json::Value::as_array)
        .and_then(|argv| {
            argv.iter()
                .map(|arg| arg.as_str().map(str::to_owned))
                .collect()
        })
        .map(Some)
        .ok_or_else(|| "Could not read the previous ExecStart arguments".into())
}

fn legacy_settings(argv: &[String], environment: &[&str]) -> Result<Option<String>, String> {
    if argv.first().map(String::as_str) != Some("/usr/bin/ffplayout") {
        return Err("The previous service does not start packaged ffplayout directly".into());
    }

    let matches = Args::command()
        .mut_args(|arg| arg.env(None))
        .try_get_matches_from(argv)
        .map_err(|_| "The previous ffplayout command line could not be migrated")?;
    let options = Args::from_arg_matches(&matches)
        .map_err(|_| "The previous ffplayout command line could not be migrated")?;

    if options.config.is_some() {
        return Ok(None);
    }

    let values: HashMap<_, _> = environment
        .iter()
        .filter_map(|value| value.split_once('='))
        .collect();
    let value = |key| values.get(key).copied();
    let mut config = HostConfig::default();

    config.server.listen = parse_value(
        "LISTEN",
        options.listen.as_deref().or_else(|| value("LISTEN")),
    )?;
    let explicit_proxies = matches.get_raw("trusted_proxy");
    config.server.trusted_proxies = match explicit_proxies {
        Some(proxies) => proxies
            .map(|proxy| proxy.to_string_lossy().into_owned())
            .collect(),
        None => value("TRUSTED_PROXY")
            .into_iter()
            .flat_map(|proxies| proxies.split(','))
            .map(str::to_owned)
            .collect(),
    };
    config.database.path = options.db.or_else(|| value("DB").map(Into::into));
    config.logging.directory = options.logs.or_else(|| value("LOGS").map(str::to_owned));
    config.logging.level = options
        .log_level
        .or_else(|| value("LOG_LEVEL").map(str::to_owned))
        .filter(|level| {
            level
                .to_ascii_lowercase()
                .parse::<log::LevelFilter>()
                .is_ok()
        });
    config.logging.backup_count = match options.log_backup_count {
        Some(count) => Some(count),
        None => parse_value("LOG_BACKUP_COUNT", value("LOG_BACKUP_COUNT"))?,
    };
    config.logging.to_console = flag(&matches, "log_to_console", value("LOG_TO_CONSOLE"));
    config.logging.timestamp = flag(&matches, "log_timestamp", value("LOG_TIMESTAMP"));
    // These optional settings could already be invalid without preventing
    // startup of the HTTP listener. Do not lose valid settings because of them.
    config.moq.bind = value("FFPLAYOUT_MOQ_BIND").and_then(|bind| bind.parse().ok());
    config.moq.public_url = value("FFPLAYOUT_MOQ_PUBLIC_URL")
        .filter(|url| super::validate_moq_url(url).is_ok())
        .map(str::to_owned);
    config.runtime.max_blocking_threads =
        value("MAX_BLOCKING_THREADS").and_then(|threads| threads.parse().ok());
    config.diagnostics.process = flag(
        &matches,
        "process_diagnostics",
        value("FFPLAYOUT_PROCESS_DIAGNOSTICS"),
    );
    config.diagnostics.timing = flag(
        &matches,
        "timing_diagnostics",
        value("FFPLAYOUT_TIMING_DIAGNOSTICS"),
    );
    let benchmark_interval = value("FFPLAYOUT_PROCESSING_BENCH_INTERVAL");
    #[cfg(feature = "processing-bench")]
    let benchmark_interval = match options.processing_bench_interval {
        Some(interval) => interval.try_into().ok(),
        None => parse_value("FFPLAYOUT_PROCESSING_BENCH_INTERVAL", benchmark_interval)?,
    };
    #[cfg(not(feature = "processing-bench"))]
    let benchmark_interval =
        parse_value("FFPLAYOUT_PROCESSING_BENCH_INTERVAL", benchmark_interval)?;
    config.diagnostics.processing_bench_interval = benchmark_interval;
    config.devices.decklink_library = value("FFPLAYOUT_DECKLINK_LIBRARY")
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .map(Path::to_owned);
    // NDI's environment variable names a directory, while TOML needs the
    // selected library file. Leave that override with the service.
    let mut table = toml::Table::try_from(config).map_err(|error| error.to_string())?;

    table.remove("permissions");
    table.retain(|_, entry| {
        let Some(section) = entry.as_table_mut() else {
            return true;
        };

        section.retain(|_, value| !value.as_array().is_some_and(Vec::is_empty));
        !section.is_empty()
    });

    if table.is_empty() {
        return Ok(None);
    }

    let contents = render_config(CONFIG_TEMPLATE, table).map_err(|error| error.to_string())?;

    HostConfig::parse(&contents)
        .map_err(|_| "The previous service settings are not valid host configuration")?;

    Ok(Some(contents))
}

fn render_config(template: &str, mut migrated: toml::Table) -> Result<String, toml::ser::Error> {
    let mut contents = String::with_capacity(template.len());
    let mut section_values = toml::Table::new();

    for line in template.lines() {
        if let Some((section, _)) = line
            .trim_start()
            .strip_prefix('[')
            .and_then(|line| line.split_once(']'))
            .filter(|(_, suffix)| suffix.trim().is_empty() || suffix.trim_start().starts_with('#'))
        {
            if !section_values.is_empty() {
                contents.push_str(&toml::to_string(&section_values)?);
                contents.push('\n');
            }

            section_values = match migrated.remove(section.trim()) {
                Some(toml::Value::Table(values)) => values,
                _ => toml::Table::new(),
            };
        }

        let migrated_value = line
            .strip_prefix("# ")
            .and_then(|comment| comment.split_once(" = "))
            .and_then(|(key, _)| section_values.remove(key).map(|value| (key, value)));

        if let Some((key, value)) = migrated_value {
            contents.push_str(&format!("{key} = {value}"));
        } else {
            contents.push_str(line);
        }

        contents.push('\n');
    }

    if !section_values.is_empty() {
        contents.push_str(&toml::to_string(&section_values)?);
    }

    if !migrated.is_empty() {
        contents.push('\n');
        contents.push_str(&toml::to_string(&migrated)?);
    }

    Ok(contents)
}

fn parse_value<T: FromStr>(name: &str, value: Option<&str>) -> Result<Option<T>, String> {
    value
        .map(str::parse)
        .transpose()
        .map_err(|_| format!("Invalid value for {name}"))
}

fn flag(matches: &clap::ArgMatches, id: &str, env: Option<&str>) -> Option<bool> {
    if matches.get_flag(id) {
        return Some(true);
    }

    env.and_then(|value| {
        BoolishValueParser::new()
            .parse_ref(&Args::command(), None, value.as_ref())
            .ok()
    })
}

pub fn migrate(snapshot: &Path, group: u32) -> Result<(), String> {
    if HostConfig::load(None)?.source.is_some() {
        return Ok(());
    }

    if let Some(migration) = snapshot_settings(snapshot).map_err(|error| error.to_string())? {
        publish_migration(
            migration,
            Path::new("/etc/ffplayout/ffplayout.toml"),
            Path::new("/etc/systemd/system/ffplayout.service.d/99-ffplayout-listen-migration.conf"),
            group,
        )
        .map_err(|error| error.to_string())?;
    }

    Ok(())
}

fn snapshot_settings(snapshot: &Path) -> io::Result<Option<Migration>> {
    let argv: Vec<String> = match fs::read_to_string(snapshot.join("argv")) {
        Ok(raw) => nul_separated(&raw).map(str::to_owned).collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let raw = fs::read_to_string(snapshot.join("unit"))?;

            let Some(argv) = unit_arguments(&raw).map_err(io::Error::other)? else {
                return Ok(None);
            };

            argv
        }
        Err(error) => return Err(error),
    };
    let captured = fs::read_to_string(snapshot.join("environment"))?;
    let inline = match fs::read_to_string(snapshot.join("inline-environment")) {
        Ok(raw) => serde_json::from_str::<Property<Vec<String>>>(&raw)
            .map_err(|_| io::Error::other("Could not read the previous Environment"))
            .map(|property| property.data)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let environment: Vec<_> = inline
        .iter()
        .map(String::as_str)
        .chain(nul_separated(&captured))
        .collect();

    let Some(config) = legacy_settings(&argv, &environment).map_err(io::Error::other)? else {
        return Ok(None);
    };
    let listen_drop_in = if snapshot.join("vendor-unit").try_exists()?
        && argv == ["/usr/bin/ffplayout", "-l", LEGACY_LISTEN]
    {
        let listen = environment
            .iter()
            .rev()
            .find_map(|value| value.strip_prefix("LISTEN="));

        listen_drop_in(
            listen,
            snapshot.join("environment-incomplete").try_exists()?,
        )
    } else {
        None
    };

    Ok(Some(Migration {
        config,
        listen_drop_in,
    }))
}

fn listen_drop_in(listen: Option<&str>, environment_incomplete: bool) -> Option<String> {
    let unset = match listen {
        _ if environment_incomplete => "LISTEN".into(),
        Some(value) => match value.parse::<SocketAddr>() {
            Ok(address) if address.to_string() == LEGACY_LISTEN => return None,
            Ok(_) => format!("LISTEN={value}"),
            Err(_) => "LISTEN".into(),
        },
        None => return None,
    };

    Some(format!(
        "# Preserve the old packaged ExecStart listener during the TOML migration.\n\
         [Service]\nUnsetEnvironment={unset}\n"
    ))
}

fn publish_migration(
    migration: Migration,
    config: &Path,
    drop_in: &Path,
    group: u32,
) -> io::Result<()> {
    if config.symlink_metadata().is_ok() {
        return Ok(());
    }

    let created_drop_in = if let Some(contents) = migration.listen_drop_in {
        let created = write_new_file(drop_in, None, 0o644, &contents)?;

        if !created && fs::read_to_string(drop_in)? != contents {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A different ffplayout migration drop-in already exists",
            ));
        }

        created
    } else {
        false
    };
    let contents = format!(
        "# Migrated from the previous ffplayout systemd service.\n{}",
        migration.config
    );
    let result = write_new_file(config, Some(group), 0o640, &contents);

    // A competing config or a failed write must not leave a new override behind.
    if !matches!(result, Ok(true)) && created_drop_in {
        fs::remove_file(drop_in)?;
    }

    result.map(|_| ())
}

fn write_new_file(path: &Path, group: Option<u32>, mode: u32, contents: &str) -> io::Result<bool> {
    let parent = path
        .parent()
        .expect("system configuration path has a parent");

    fs::create_dir_all(parent)?;

    let mut staged = tempfile::NamedTempFile::new_in(parent)?;

    staged.write_all(contents.as_bytes())?;
    if let Some(group) = group {
        fchown(staged.as_file(), None, Some(group))?;
    }

    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    staged.as_file().sync_all()?;

    match staged.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(failure) if failure.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(failure) => Err(failure.error),
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::MetadataExt};

    use super::{
        HostConfig, Migration, legacy_settings, publish_migration, render_config,
        snapshot_settings, unit_arguments, write_new_file,
    };

    #[test]
    fn migration_preserves_comments_on_section_headers() {
        let template = "  [ server ] # Web server\n# listen = \"127.0.0.1:8787\"\n";
        let migrated = toml::from_str("[server]\nlisten = \"0.0.0.0:8787\"\n").unwrap();

        let rendered = render_config(template, migrated).unwrap();
        let config = HostConfig::parse(&rendered).unwrap();

        assert_eq!(
            rendered,
            "  [ server ] # Web server\nlisten = \"0.0.0.0:8787\"\n"
        );
        assert_eq!(config.server.listen.unwrap().to_string(), "0.0.0.0:8787");
    }

    #[test]
    fn reads_inline_environment_for_a_stopped_service() {
        let snapshot = tempfile::tempdir().unwrap();

        fs::write(
            snapshot.path().join("unit"),
            r#"{"type":"a(sasbttttuii)","data":[["/usr/bin/ffplayout",["/usr/bin/ffplayout"],false,0,0,0,0,0,0,0]]}"#,
        )
        .unwrap();
        fs::write(snapshot.path().join("environment"), "").unwrap();
        fs::write(
            snapshot.path().join("inline-environment"),
            r#"{"type":"as","data":["LISTEN=0.0.0.0:9000","SETUP_TOKEN=secret-token"]}"#,
        )
        .unwrap();

        let migration = snapshot_settings(snapshot.path()).unwrap().unwrap();
        let config = HostConfig::parse(&migration.config).unwrap();

        assert_eq!(config.server.listen.unwrap().port(), 9000);
        assert!(!migration.config.contains("secret-token"));
        assert!(migration.listen_drop_in.is_none());
    }

    #[test]
    fn migrates_the_old_listener_and_prioritizes_legacy_cli() {
        let argv = unit_arguments(
            r#"{"type":"a(sasbttttuii)","data":[["/usr/bin/ffplayout",["/usr/bin/ffplayout","-l","0.0.0.0:8787","--log-level","debug"],false,0,0,0,0,0,0,0]]}"#,
        )
        .unwrap()
        .unwrap();
        let contents = legacy_settings(
            &argv,
            &[
                "LISTEN=127.0.0.1:8888",
                "TRUSTED_PROXY=10.0.0.1,10.0.0.2",
                "LOG_LEVEL=info",
                "LOG_TO_CONSOLE=false",
                "DB=/srv/with spaces/ffplayout.db",
                "FFPLAYOUT_PROCESS_DIAGNOSTICS=true",
                "FFPLAYOUT_MOQ_BIND=invalid",
                "FFPLAYOUT_MOQ_PUBLIC_URL=invalid",
                "MAX_BLOCKING_THREADS=0",
                "FFPLAYOUT_DECKLINK_LIBRARY=relative.so",
                "SETUP_TOKEN=secret-token",
                "SMTP_PASSWORD=secret-password",
            ],
        )
        .unwrap()
        .unwrap();
        let config = HostConfig::parse(&contents).unwrap();

        assert_eq!(config.server.listen.unwrap().to_string(), "0.0.0.0:8787");
        assert_eq!(config.server.trusted_proxies, ["10.0.0.1", "10.0.0.2"]);
        assert_eq!(config.logging.level.as_deref(), Some("debug"));
        assert_eq!(config.logging.to_console, Some(false));
        assert_eq!(
            config.database.path.unwrap().to_str(),
            Some("/srv/with spaces/ffplayout.db")
        );
        assert_eq!(config.diagnostics.process, Some(true));
        assert_eq!(config.moq.bind, None);
        assert_eq!(config.moq.public_url, None);
        assert_eq!(config.runtime.max_blocking_threads, None);
        assert_eq!(config.devices.decklink_library, None);
        assert!(!contents.contains("secret-"));
        assert!(contents.contains("listen = \"0.0.0.0:8787\""));
        assert!(!contents.contains("# listen ="));
        assert!(contents.contains("[permissions.media]\n# upload = true"));
        assert!(contents.contains("[permissions.playlists]\n# write = true"));
        assert!(contents.contains("[moq]\n# bind = \"0.0.0.0:8089\""));
    }

    #[test]
    fn publishes_once_with_group_read_permissions() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("ffplayout.toml");
        let group = root.path().metadata().unwrap().gid();

        assert!(write_new_file(&config, Some(group), 0o640, "original = true").unwrap());
        assert!(!write_new_file(&config, Some(group), 0o640, "original = false").unwrap());

        assert!(
            fs::read_to_string(&config)
                .unwrap()
                .ends_with("original = true")
        );
        assert_eq!(config.metadata().unwrap().mode() & 0o777, 0o640);
        assert_eq!(config.metadata().unwrap().gid(), group);
    }

    #[test]
    fn stock_unit_keeps_its_listener_when_listen_environment_conflicts() {
        let snapshot = tempfile::tempdir().unwrap();
        let path = snapshot.path();

        fs::write(
            path.join("argv"),
            ["/usr/bin/ffplayout", "-l", "0.0.0.0:8787", ""].join("\0"),
        )
        .unwrap();
        fs::write(path.join("environment"), "LISTEN=127.0.0.1:8787\0").unwrap();
        fs::write(path.join("vendor-unit"), "").unwrap();

        let migration = snapshot_settings(path).unwrap().unwrap();
        let config = HostConfig::parse(&migration.config).unwrap();

        assert_eq!(config.server.listen.unwrap().to_string(), "0.0.0.0:8787");
        assert!(
            migration
                .listen_drop_in
                .unwrap()
                .ends_with("UnsetEnvironment=LISTEN=127.0.0.1:8787\n")
        );

        fs::write(path.join("environment-incomplete"), "").unwrap();

        let migration = snapshot_settings(path).unwrap().unwrap();

        assert!(
            migration
                .listen_drop_in
                .unwrap()
                .ends_with("UnsetEnvironment=LISTEN\n")
        );
    }

    #[test]
    fn failed_config_publication_removes_the_new_drop_in() {
        let directory = tempfile::tempdir().unwrap();
        let blocked = directory.path().join("blocked");
        let drop_in = directory.path().join("drop-in.conf");
        let group = directory.path().metadata().unwrap().gid();
        let migration = Migration {
            config: "[server]\nlisten = \"0.0.0.0:8787\"\n".into(),
            listen_drop_in: Some("[Service]\nUnsetEnvironment=LISTEN\n".into()),
        };

        fs::write(&blocked, "").unwrap();

        assert!(
            publish_migration(migration, &blocked.join("ffplayout.toml"), &drop_in, group).is_err()
        );
        assert!(!drop_in.exists());
    }
}
