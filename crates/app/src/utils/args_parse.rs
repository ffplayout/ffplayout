use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[cfg(target_family = "unix")]
use std::os::unix::fs::MetadataExt;

use clap::{CommandFactory, FromArgMatches, Parser, ValueEnum, parser::ValueSource};
use inquire::{Confirm, CustomType, Password, PasswordDisplayMode, Text};

#[cfg(target_family = "unix")]
use tokio::fs;

use crate::db::storage::Pool;
use crate::{
    ARGS,
    db::{
        handles,
        models::{Channel, User},
    },
    middleware::client_ip::TrustedProxy,
    utils::{config::OutputMode, config_dump, errors::ProcessError, host_config::HostConfig},
};

const DEFAULT_LISTEN_ADDRESS: &str = "127.0.0.1:8787";

/// Process-local output selection; `null` is deliberately not a stored OutputMode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliOutput {
    Desktop,
    Hls,
    Stream,
    Null,
}

impl CliOutput {
    pub fn mode(self) -> OutputMode {
        match self {
            Self::Desktop => OutputMode::Desktop,
            Self::Hls => OutputMode::HLS,
            Self::Stream | Self::Null => OutputMode::Stream,
        }
    }
}

#[derive(Parser, Debug, Default, Clone)]
#[clap(version,
    about = "ffplayout - 24/7 broadcasting solution",
    long_about = Some("ffplayout - 24/7 broadcasting solution\n
Stream dynamic playlists or folder contents with the power of ffmpeg.
The target can be an HLS playlist, rtmp/srt/udp server, desktop player
or any other output supported by ffmpeg.\n
ffplayout also provides a web frontend and API to control streaming,
manage config, files, text overlay, etc."),
next_line_help = false,
)]
pub struct Args {
    #[clap(
        long,
        help_heading = "General",
        help = "Load host settings from this TOML file"
    )]
    pub config: Option<PathBuf>,

    #[clap(skip)]
    pub host: HostConfig,

    #[clap(
        short,
        long,
        help_heading = Some("Initial Setup"),
        help = "Initialize defaults: global admin, paths, settings, etc."
    )]
    pub init: bool,

    #[clap(short, long, help_heading = Some("Initial Setup"), help = "Create admin user")]
    pub username: Option<String>,

    #[clap(short, long, help_heading = Some("Initial Setup"), help = "Admin mail address")]
    pub mail: Option<String>,

    #[clap(short, long, help_heading = Some("Initial Setup"), help = "Admin password")]
    pub password: Option<String>,

    #[clap(
        long,
        help_heading = Some("Initial Setup"),
        help = "Enable two-factor authentication for admin user",
        value_name = "TRUE/FALSE"
    )]
    pub two_factor: Option<bool>,

    #[clap(long, env, help_heading = Some("Initial Setup"), help = "SMTP server for system mails")]
    pub smtp_server: Option<String>,

    #[clap(long, env, help_heading = Some("Initial Setup"), help = "SMTP user for system mails")]
    pub smtp_user: Option<String>,

    #[clap(long, env, help_heading = Some("Initial Setup"), help = "SMTP password for system mails")]
    pub smtp_password: Option<String>,

    #[clap(long, env, help_heading = Some("Initial Setup"), help = "Use TLS for system SMTP", value_name = "TRUE/FALSE")]
    pub smtp_starttls: Option<String>,

    #[clap(long, env, help_heading = Some("Initial Setup"), help = "SMTP port for system mail")]
    pub smtp_port: Option<u16>,

    #[clap(long, env, help_heading = Some("Initial Setup / General"), help = "Storage root path")]
    pub storage: Option<String>,

    #[clap(long, env, help_heading = Some("Initial Setup / General"), help = "Logging path")]
    pub logs: Option<String>,

    #[clap(long, env, help_heading = Some("Initial Setup / General"), help = "Path to public files, also HLS playlists")]
    pub public: Option<String>,

    #[clap(long, help_heading = Some("Initial Setup / Playlist"), help = "Path to playlist, or playlist root folder")]
    pub playlists: Option<String>,

    #[clap(long, help_heading = Some("General"), help = "Add or update a global admin user")]
    pub user_set: bool,

    #[clap(long, help_heading = Some("General"), help = "Disabling two-factor authentication")]
    pub disable_two_factor: bool,

    #[clap(long, env, help_heading = Some("General"), help = "Path to database file")]
    pub db: Option<PathBuf>,

    #[clap(
        long,
        help_heading = Some("General"),
        conflicts_with_all = ["init", "user_set", "list_channels", "channel", "YYYY-MM-DD", "validate", "foreground", "test_mail"],
        help = "Drop database. WARNING: this will delete all configurations!"
    )]
    pub drop_db: bool,

    #[clap(long, conflicts_with_all = ["import_config", "init", "drop_db", "user_set", "channel"], help_heading = Some("General"), help = "Export all installation settings as versioned JSON")]
    pub dump_config: bool,

    #[clap(long, conflicts_with_all = ["channel", "init", "drop_db", "user_set"], help_heading = Some("General"), help = "Restore JSON settings into a fresh database")]
    pub import_config: Option<PathBuf>,

    #[clap(long, help_heading = Some("General"), help = "List available channel ids")]
    pub list_channels: bool,

    #[clap(
        short,
        env,
        long,
        help_heading = Some("General"),
        help = "Listen on IP:PORT; defaults to 127.0.0.1:8787 when no arguments are passed"
    )]
    pub listen: Option<String>,

    #[clap(
        long,
        env,
        value_delimiter = ',',
        value_parser = TrustedProxy::parse,
        help_heading = Some("General"),
        help = "Reverse proxy IP or CIDR whose X-Forwarded-For/X-Real-IP headers are trusted; loopback is always trusted"
    )]
    pub trusted_proxy: Vec<TrustedProxy>,

    #[clap(
        long,
        env,
        help_heading = Some("General"),
        help = "Allow initial web setup without a token for loopback clients"
    )]
    pub allow_local_setup_without_token: bool,

    #[clap(
        long,
        env,
        help_heading = Some("General"),
        help = "Override logging level: trace, debug, info, warn, error"
    )]
    pub log_level: Option<String>,

    #[clap(long, env, help_heading = Some("General"), help = "Log to console")]
    pub log_to_console: bool,

    #[clap(long, env, help_heading = Some("General"), help = "Keep log file for given days")]
    pub log_backup_count: Option<usize>,

    #[clap(long, env, help_heading = Some("General"), help = "Add timestamp to log line")]
    pub log_timestamp: bool,

    #[cfg(feature = "processing-bench")]
    #[clap(
        long,
        env = "FFPLAYOUT_PROCESSING_BENCH_INTERVAL",
        help_heading = Some("Diagnostics"),
        help = "CPU pipeline benchmark report interval in seconds (default: 1 with --log-to-console, otherwise 10)",
        value_name = "SECONDS",
        value_parser = positive_seconds
    )]
    pub processing_bench_interval: Option<u64>,

    #[clap(
        short,
        long,
        env,
        help_heading = Some("General / Playout"),
        help = "Channels by ids to process (for export config, generate playlist, foreground running, etc.)",
        num_args = 1..,
    )]
    pub channel: Option<Vec<i32>>,

    #[clap(
        short,
        long,
        help_heading = Some("Playlist"),
        help = "Generate playlist for dates, like: 2022-01-01 - 2022-01-10",
        name = "YYYY-MM-DD",
        num_args = 1..,
    )]
    pub generate: Option<Vec<String>>,

    #[clap(long, help_heading = Some("Playlist"), help = "Optional path list for playlist generations", num_args = 1..)]
    pub paths: Option<Vec<PathBuf>>,

    #[clap(
        short,
        long,
        help_heading = Some("Playlist"),
        help = "Start time in 'hh:mm:ss', 'now' for start with first"
    )]
    pub start: Option<String>,

    #[clap(short = 'T', long, help_heading = Some("Playlist"), help = "JSON template file for generating playlist")]
    pub template: Option<PathBuf>,

    #[clap(long, help_heading = Some("Playlist"), help = "Only validate given playlist")]
    pub validate: bool,

    #[clap(long, env, help_heading = Some("Playout"), help = "Run playout without webserver and frontend")]
    pub foreground: bool,

    #[clap(short, long, help_heading = Some("Playout"), help = "Play folder content")]
    pub folder: Option<PathBuf>,

    #[clap(short, long, help_heading = Some("Playout"), value_enum, help = "Override output for this run: desktop, hls, stream, null (encode and discard)")]
    pub output: Option<CliOutput>,

    #[clap(short, long, help_heading = Some("Playout"), help = "Set audio volume")]
    pub volume: Option<f64>,

    #[clap(long, help_heading = Some("Playout"), help = "Skip validation process")]
    pub skip_validation: bool,

    #[clap(long, hide = true, help = "Set fake time (for debugging)")]
    pub fake_time: Option<String>,

    #[clap(long, hide = true, help = "Send a test email (for debugging)")]
    pub test_mail: bool,

    #[clap(
        long,
        hide = true,
        env = "FFPLAYOUT_PROCESS_DIAGNOSTICS",
        help = "Log process memory and CPU usage at clip and live transitions"
    )]
    pub process_diagnostics: bool,

    #[clap(
        long,
        hide = true,
        env = "FFPLAYOUT_TIMING_DIAGNOSTICS",
        help = "Collect output timing and encoding-worker diagnostics (periodic reports require trace logging)"
    )]
    pub timing_diagnostics: bool,
}

pub fn parse_args() -> Args {
    try_parse_args_from(std::env::args_os()).unwrap_or_else(|error| error.exit())
}

fn try_parse_args_from<I, T>(args: I) -> Result<Args, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    parse_with_host_path(args, None)
}

pub fn reload_args(path: Option<&Path>) -> Result<Args, clap::Error> {
    parse_with_host_path(std::env::args_os(), path)
}

fn parse_with_host_path<I, T>(args: I, pinned: Option<&Path>) -> Result<Args, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let args = args.into_iter().map(Into::into).collect::<Vec<_>>();
    let bare = args.len() == 1;
    let matches = Args::command().try_get_matches_from(args)?;
    let mut parsed = Args::from_arg_matches(&matches)?;
    if parsed.drop_db && matches.value_source("listen") == Some(ValueSource::CommandLine) {
        return Err(Args::command().error(
            clap::error::ErrorKind::ArgumentConflict,
            "the argument '--drop-db' cannot be used with '--listen'",
        ));
    }
    let host = HostConfig::load(pinned.or(parsed.config.as_deref()))
        .map_err(|error| clap::Error::raw(clap::error::ErrorKind::InvalidValue, error))?;
    let explicit = |id| {
        matches!(
            matches.value_source(id),
            Some(ValueSource::CommandLine | ValueSource::EnvVariable)
        )
    };
    let maintenance = parsed.init
        || parsed.dump_config
        || parsed.import_config.is_some()
        || parsed.drop_db
        || parsed.user_set
        || parsed.list_channels
        || parsed.foreground
        || parsed.generate.is_some()
        || parsed.validate
        || parsed.channel.is_some();

    if !explicit("listen")
        && !maintenance
        && (bare || parsed.config.is_some() || host.server.listen.is_some())
    {
        parsed.listen = Some(host.server.listen.map_or_else(
            || DEFAULT_LISTEN_ADDRESS.to_owned(),
            |address| address.to_string(),
        ));
    }

    if matches.value_source("listen") == Some(ValueSource::EnvVariable) && maintenance {
        parsed.listen = None;
    }

    if !explicit("trusted_proxy") {
        parsed.trusted_proxy = host
            .server
            .trusted_proxies
            .iter()
            .map(|proxy| TrustedProxy::parse(proxy))
            .collect::<Result<_, _>>()
            .map_err(|error| clap::Error::raw(clap::error::ErrorKind::InvalidValue, error))?;
    }

    parsed.db = parsed.db.or_else(|| host.database.path.clone());
    parsed.logs = parsed.logs.or_else(|| host.logging.directory.clone());
    parsed.log_level = parsed.log_level.or_else(|| host.logging.level.clone());
    parsed.log_backup_count = parsed.log_backup_count.or(host.logging.backup_count);

    if !explicit("log_to_console") {
        parsed.log_to_console = host.logging.to_console.unwrap_or_default();
    }

    if !explicit("log_timestamp") {
        parsed.log_timestamp = host.logging.timestamp.unwrap_or_default();
    }

    if !explicit("process_diagnostics") {
        parsed.process_diagnostics = host.diagnostics.process.unwrap_or_default();
    }

    if !explicit("timing_diagnostics") {
        parsed.timing_diagnostics = host.diagnostics.timing.unwrap_or_default();
    }

    #[cfg(feature = "processing-bench")]
    {
        parsed.processing_bench_interval = parsed.processing_bench_interval.or_else(|| {
            host.diagnostics
                .processing_bench_interval
                .map(std::num::NonZeroU64::get)
        });
    }

    parsed.host = host;

    Ok(parsed)
}

#[cfg(feature = "processing-bench")]
impl Args {
    pub fn processing_bench_report_interval(&self) -> u64 {
        self.processing_bench_interval
            .unwrap_or(if self.log_to_console { 1 } else { 10 })
    }
}

#[cfg(feature = "processing-bench")]
fn positive_seconds(value: &str) -> Result<u64, String> {
    let seconds = value
        .parse::<u64>()
        .map_err(|_| "must be a positive whole number of seconds".to_string())?;

    if seconds == 0 {
        Err("must be at least one second".to_string())
    } else {
        Ok(seconds)
    }
}

fn global_user(args: &mut Args) {
    if args.username.is_none() {
        args.username = Text::new("Username:").prompt().ok();
    }

    if args.password.is_none() {
        args.password = Password::new("Password:")
            .with_display_mode(PasswordDisplayMode::Masked)
            .prompt()
            .ok();
    }

    if args.mail.is_none() {
        args.mail = Text::new("Email:").prompt().ok();
    }

    if args.two_factor.is_none() {
        args.two_factor = Confirm::new("Enable two-factor authentication?")
            .with_default(true)
            .prompt()
            .ok();
    }
}

fn clean_input(input: &str) -> String {
    input
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_string()
}

pub async fn init_args(pool: &Pool) -> Result<bool, ProcessError> {
    let mut args = ARGS.clone();
    let mut init = false;

    if !args.dump_config {
        init = handles::db_migrate(pool).await?;
    }

    if args.dump_config {
        let path = config_dump::dump(pool).await?;

        println!(
            "Exported settings to {} (contains secrets; keep private)",
            path.display()
        );

        return Ok(false);
    }

    if let Some(path) = &args.import_config {
        config_dump::import(pool, path).await?;
        println!("Settings restored. Start ffplayout normally to use the imported configuration.");

        return Ok(false);
    }

    let channels = handles::select_related_channels(pool, None)
        .await
        .unwrap_or(vec![Channel::default()]);

    if args.init {
        let check_user = handles::select_users(pool).await;
        let mut global = handles::select_global(pool).await?;

        if check_user.unwrap_or_default().is_empty() {
            global_user(&mut args);
        }

        if let Some(st) = args.storage {
            global.storage = st;
        } else {
            global.storage = Text::new("Storage path:")
                .with_default(&global.storage)
                .with_formatter(&clean_input)
                .prompt()?;
        }

        if let Some(pl) = args.playlists {
            global.playlists = pl;
        } else {
            global.playlists = Text::new("Playlist path:")
                .with_default(&global.playlists)
                .with_formatter(&clean_input)
                .prompt()?;
        }

        if let Some(lp) = args.logs {
            global.logs = lp;
        } else {
            global.logs = Text::new("Logging path:")
                .with_default(&global.logs)
                .with_formatter(&clean_input)
                .prompt()?;
        }

        if let Some(p) = args.public {
            global.public = p;
        } else {
            global.public = Text::new("Public (HLS) path:")
                .with_default(&global.public)
                .with_formatter(&clean_input)
                .prompt()?;
        }

        if let Some(smtp) = args.smtp_server {
            global.smtp_server = smtp;
        } else {
            global.smtp_server = Text::new("SMTP server:")
                .with_default(&global.smtp_server)
                .with_formatter(&clean_input)
                .prompt()?;
        }

        if let Some(user) = args.smtp_user {
            global.smtp_user = user;
        } else {
            global.smtp_user = Text::new("SMTP user:")
                .with_default(&global.smtp_user)
                .with_formatter(&clean_input)
                .prompt()?;
        }

        if let Some(pass) = args.smtp_password {
            global.smtp_password = pass;
        } else {
            let pass = Password::new("SMTP password:")
                .with_help_message("Hit enter to use existing one")
                .with_display_mode(PasswordDisplayMode::Masked)
                .prompt()?;

            if !pass.is_empty() {
                global.smtp_password = pass;
            }
        }

        match args.smtp_starttls {
            Some(val) => match val.to_lowercase().as_str() {
                "true" => global.smtp_starttls = true,
                "false" => global.smtp_starttls = false,
                _ => {
                    return Err(ProcessError::Input(
                        "--smtp-starttls accept true or false".to_string(),
                    ));
                }
            },
            None => {
                global.smtp_starttls = Confirm::new("SMTP use TLS").with_default(false).prompt()?;
            }
        }

        // if args.smtp_starttls {
        //     global.smtp_starttls = true;
        // } else {
        //     global.smtp_starttls = Confirm::new("SMTP use TLS").with_default(false).prompt()?;
        // }

        if let Some(port) = args.smtp_port {
            global.smtp_port = port;
        } else {
            global.smtp_port = CustomType::<u16>::new("SMTP port:")
                .with_default(global.smtp_port)
                .prompt()?;
        }

        handles::update_global(pool, global.clone()).await?;
        handles::mark_setup_completed(pool).await?;

        let mut channel = handles::select_channel(pool, &1).await?;
        channel.public = global.public;
        channel.playlists = global.playlists;
        channel.storage = global.storage;

        let mut storage_path = PathBuf::from(channel.storage.clone());

        if global.shared {
            storage_path = storage_path.join("1");

            channel.public = Path::new(&channel.public)
                .join("1")
                .to_string_lossy()
                .to_string();
            channel.playlists = Path::new(&channel.playlists)
                .join("1")
                .to_string_lossy()
                .to_string();
            channel.storage = storage_path.to_string_lossy().to_string();
        };

        handles::update_channel(pool, 1, channel).await?;

        #[cfg(target_family = "unix")]
        {
            update_permissions().await?;
        }

        println!("\nSet global settings done...");
    } else if args.user_set {
        global_user(&mut args);
    }

    if let Some(username) = args.username {
        let chl: Vec<i32> = channels.clone().iter().map(|c| c.id).collect();

        let ff_user = User {
            access_version: 0,
            id: 0,
            mail: Some(args.mail.unwrap()),
            username: username.clone(),
            password: args.password.unwrap(),
            role_id: Some(1),
            channel_ids: Some(chl.clone()),
            two_factor: args.two_factor.unwrap_or(true),
            token: None,
        };

        handles::insert_or_update_user(pool, ff_user).await?;

        println!("Create/update global admin user \"{username}\" done...");
    }

    if ARGS.list_channels {
        let chl = channels
            .iter()
            .map(|c| (c.id, c.name.clone()))
            .collect::<Vec<(i32, String)>>();

        println!(
            "Available channels:\n{}",
            chl.iter()
                .map(|(i, t)| format!("    {i}: '{t}'"))
                .collect::<Vec<String>>()
                .join("\n")
        );
    }

    Ok(init)
}

#[cfg(target_family = "unix")]
async fn update_permissions() -> Result<(), ProcessError> {
    use crate::db::{DB_PATH, database_files};

    if !nix::unistd::Uid::current().is_root() {
        return Ok(());
    }

    let db_path = DB_PATH
        .as_ref()
        .map_err(|error| ProcessError::IO(error.to_string()))?;
    let parent = db_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let metadata = fs::metadata(parent).await?;
    let uid = nix::unistd::Uid::from_raw(metadata.uid());
    if uid.is_root() {
        return Ok(());
    }

    let user = nix::unistd::User::from_uid(uid)
        .map_err(std::io::Error::from)?
        .ok_or_else(|| {
            ProcessError::Custom(format!("No user for database directory owner {uid}"))
        })?;

    println!("Adjust DB permission...");
    for path in database_files(db_path.as_ref()) {
        match nix::unistd::chown(&path, Some(user.uid), Some(user.gid)) {
            Ok(()) => {}
            Err(nix::errno::Errno::ENOENT) if path != db_path.as_ref() => {}
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_LISTEN_ADDRESS, try_parse_args_from};

    #[test]
    fn null_output_is_a_cli_only_override() {
        let args = try_parse_args_from(["ffplayout", "--output", "null"]).unwrap();
        assert_eq!(args.output, Some(super::CliOutput::Null));
        assert!("null".parse::<crate::utils::config::OutputMode>().is_err());
        assert!(try_parse_args_from(["ffplayout", "--output", "invalid"]).is_err());
        assert!(try_parse_args_from(["ffplayout"]).unwrap().output.is_none());
    }

    #[test]
    fn timing_diagnostics_is_hidden_and_supports_env() {
        use clap::CommandFactory;
        let args = try_parse_args_from(["ffplayout", "--timing-diagnostics"]).unwrap();
        assert!(args.timing_diagnostics);
        let mut command = super::Args::command();
        assert!(
            !command
                .render_long_help()
                .to_string()
                .contains("--timing-diagnostics")
        );
        assert_eq!(
            command
                .get_arguments()
                .find(|arg| arg.get_id() == "timing_diagnostics")
                .unwrap()
                .get_env(),
            Some(std::ffi::OsStr::new("FFPLAYOUT_TIMING_DIAGNOSTICS"))
        );
        let expected = std::env::var("FFPLAYOUT_TIMING_DIAGNOSTICS")
            .map(|value| value.parse::<bool>().unwrap())
            .unwrap_or(false);
        assert_eq!(
            try_parse_args_from(["ffplayout"])
                .unwrap()
                .timing_diagnostics,
            expected
        );
    }

    #[cfg(feature = "processing-bench")]
    use super::Args;

    #[test]
    fn process_diagnostics_start_parameter_is_hidden() {
        use clap::CommandFactory;
        let args = try_parse_args_from(["ffplayout", "--process-diagnostics"]).unwrap();
        assert!(args.process_diagnostics);
        assert!(
            !super::Args::command()
                .render_long_help()
                .to_string()
                .contains("--process-diagnostics")
        );
        let expected = std::env::var("FFPLAYOUT_PROCESS_DIAGNOSTICS")
            .map(|value| value.parse::<bool>().unwrap())
            .unwrap_or(false);
        assert_eq!(
            try_parse_args_from(["ffplayout"])
                .unwrap()
                .process_diagnostics,
            expected
        );
        assert_eq!(
            super::Args::command()
                .get_arguments()
                .find(|argument| argument.get_id() == "process_diagnostics")
                .unwrap()
                .get_env(),
            Some(std::ffi::OsStr::new("FFPLAYOUT_PROCESS_DIAGNOSTICS"))
        );
    }

    #[test]
    fn host_config_listener_yields_to_cli_and_never_starts_maintenance_server() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("ffplayout.toml");
        let file = file.to_str().unwrap();

        std::fs::write(
            file,
            "[server]\nlisten = '127.0.0.1:8940'\n[logging]\nto_console = true",
        )
        .unwrap();

        let server = try_parse_args_from(["ffplayout", "--config", file]).unwrap();
        let override_address =
            try_parse_args_from(["ffplayout", "--config", file, "--listen", "127.0.0.1:8941"])
                .unwrap();
        let maintenance = try_parse_args_from([
            "ffplayout",
            "--config",
            file,
            "--channel",
            "1",
            "--generate",
            "2026-12-06",
        ])
        .unwrap();

        assert_eq!(server.listen.as_deref(), Some("127.0.0.1:8940"));
        assert!(server.log_to_console);
        assert_eq!(override_address.listen.as_deref(), Some("127.0.0.1:8941"));
        assert!(maintenance.listen.is_none());
    }

    #[test]
    fn no_arguments_default_to_local_api_listener() {
        let args = try_parse_args_from(["ffplayout"]).expect("arguments should parse");

        assert_eq!(args.listen.as_deref(), Some(DEFAULT_LISTEN_ADDRESS));
    }

    #[test]
    fn explicit_arguments_do_not_enable_default_listener() {
        let args = try_parse_args_from(["ffplayout", "--channel", "1", "--foreground"])
            .expect("arguments should parse");

        assert_eq!(args.listen, None);
        assert_eq!(args.channel, Some(vec![1]));
        assert!(args.foreground);
    }

    #[test]
    fn explicit_listener_is_preserved() {
        let args = try_parse_args_from(["ffplayout", "--listen", "0.0.0.0:9000"])
            .expect("arguments should parse");

        assert_eq!(args.listen.as_deref(), Some("0.0.0.0:9000"));
    }

    #[cfg(feature = "processing-bench")]
    #[test]
    fn processing_bench_interval_defaults_to_one_second_with_console_logging() {
        let args = Args {
            log_to_console: true,
            ..Default::default()
        };

        assert_eq!(args.processing_bench_report_interval(), 1);
    }

    #[cfg(feature = "processing-bench")]
    #[test]
    fn processing_bench_interval_defaults_to_ten_seconds_without_console_logging() {
        assert_eq!(Args::default().processing_bench_report_interval(), 10);
    }

    #[cfg(feature = "processing-bench")]
    #[test]
    fn explicit_processing_bench_interval_overrides_the_default() {
        let args = Args {
            processing_bench_interval: Some(5),
            ..Default::default()
        };

        assert_eq!(args.processing_bench_report_interval(), 5);
    }
}
