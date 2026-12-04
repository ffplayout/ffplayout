# Host configuration and file permissions

Add an optional Linux host configuration at `/etc/ffplayout/ffplayout.toml`.
Keep channel, playlist, ingest and output settings in SQLite so they remain
editable through the web UI and API. Keep the existing JSON settings
export/import for the database.

## 1. Load and validate host settings

- [ ] Read the default TOML path when present. Consider an explicit
  `--config <path>` for development, containers and other operating systems.
  Continue with the existing defaults if the default file is absent. Report an
  explicitly requested missing file or an invalid file with a clear error.
- [ ] Resolve settings in the order CLI, environment, TOML, built-in defaults.
  Preserve existing environment variables and CLI flags. Treat an explicitly
  empty trusted-proxy list in the file as empty, with the existing implicit
  trust for loopback.
- [ ] Use typed settings. Validate listen addresses, proxy IPs and CIDRs, log
  levels, paths and positive thread counts before starting the service. Report
  unknown keys with enough context to fix spelling mistakes.
- [ ] Load host settings once at process startup. Document which changes require
  a service restart. Keep setup tokens, SMTP passwords and other credentials
  in their existing delivery mechanisms. Keep allocator, Tokio and other
  library startup variables in the process environment.
- [ ] Review the packaged [systemd unit](../assets/ffplayout.service), which
  currently passes `-l 0.0.0.0:8787`. Keep that packaged default effective
  while allowing the TOML listen address to take effect. Apply the server
  listen setting only in server mode, so maintenance commands such as
  `--generate`, `--validate`, `--dump-config` and `--import-config` stay
  usable on the same host.

### Settings to migrate or retain

| Group | Existing environment variables | Recommendation |
| --- | --- | --- |
| HTTP | `LISTEN`, `TRUSTED_PROXY` | Put the bind address and a list of trusted IPs or CIDRs under `[server]`. |
| Database | `DB` | Put the SQLite file or existing database directory under `[database]`. |
| Logging | `LOG_LEVEL`, `LOG_TO_CONSOLE`, `LOG_BACKUP_COUNT`, `LOG_TIMESTAMP`, `LOGS` | Put process logging overrides under `[logging]`. Preserve the existing use of `LOGS` during `--init`. |
| MoQ | `FFPLAYOUT_MOQ_BIND`, `FFPLAYOUT_MOQ_PUBLIC_URL` | Put the bind address and optional public relay URL under `[moq]`. Preserve the same-origin WebSocket default when the URL is unset. |
| Device runtimes | `NDI_RUNTIME_DIR_V6`, `FFPLAYOUT_DECKLINK_LIBRARY` | Consider optional host settings. Forward them through the device runtime loaders and retain the platform restrictions. |
| Diagnostics | `FFPLAYOUT_PROCESS_DIAGNOSTICS`, `FFPLAYOUT_TIMING_DIAGNOSTICS`, `FFPLAYOUT_PROCESSING_BENCH_INTERVAL`, `MAX_BLOCKING_THREADS` | Consider optional sections for diagnostics and runtime tuning. Preserve the benchmark build-feature requirement. |
| Installation | `SETUP_TOKEN`, `ALLOW_LOCAL_SETUP_WITHOUT_TOKEN`, `STORAGE`, `SMTP_SERVER`, `SMTP_USER`, `SMTP_PASSWORD`, `SMTP_STARTTLS`, `SMTP_PORT` | Keep the current setup mechanisms. Storage and SMTP defaults enter SQLite through `--init`. |
| CLI and public files | `CHANNEL`, `FOREGROUND`, `PUBLIC` | Keep channel selection and foreground mode as invocation settings. Preserve the two uses of `PUBLIC` as a setup value and a global HTTP path override. The playlist root currently has a CLI setup flag but no environment variable. |

Build and test variables remain outside the TOML. For the first implementation,
prioritize HTTP, trusted proxies, database, logging, MoQ and permissions.
Device paths and diagnostics can follow if needed.

## 2. Add installation-wide permissions

Example for a host where ffplayout can read and play existing media and
playlists, while operators manage those files outside the service.

```toml
[server]
listen = "0.0.0.0:8787"
trusted_proxies = ["10.0.0.10", "10.0.0.11"]

[database]
path = "/usr/share/ffplayout/db/ffplayout.db"

[logging]
level = "info"
backup_count = 14

[moq]
bind = "0.0.0.0:8089"

[permissions.media]
upload = false
delete = false
move = false
create_directory = false

[permissions.playlists]
write = false
update = false
delete = false
```

- [ ] Default omitted permission switches to `true` for existing installs.
  An installation-wide denial applies to every role, including global admins.
  Existing role and channel authorization still governs allowed operations.
- [ ] Enforce each media permission independently in the corresponding
  [API routes](../crates/app/src/api/path.rs#L53). Upload covers starting,
  resuming and completing media uploads. Delete covers files and folders,
  including recursive removal. Move covers renaming as well as relocation.
  Folder creation has its own switch.
- [ ] Give playlist permissions independent meanings. `write` allows creating
  a new playlist, `update` allows changing or replacing an existing playlist,
  and `delete` allows deleting an existing playlist.
- [ ] Apply `write` or `update` when saving, importing or generating a
  playlist, depending on whether the target already exists. Include API
  generation and CLI `--generate`. Playlist import uses these permissions
  independently of media uploads. Check existence at the point of mutation
  so concurrent requests cannot turn an allowed creation into a replacement.
- [ ] Protect playlist files and directories when media and playlist roots
  overlap. Check resolved source and destination paths before media mutations,
  including moves or recursive deletes of parent directories. Reuse existing
  path and symlink handling.
- [ ] Enforce the policy server-side, before writing files or processing an
  upload body. Return HTTP `403 Forbidden` for blocked API actions and a clear
  error for blocked CLI generation. Expose effective permissions to the
  authenticated frontend and disable the corresponding controls, including
  keyboard actions.
- [ ] Preserve reading, browsing and playback. Keep HLS segment publication,
  recording and internal retention independent of these operator permissions.
  Use operating-system permissions or read-only mounts when external
  processes must also be prevented from modifying files.

## 3. Verify and document

- [ ] Test precedence and backward compatibility, malformed TOML, invalid
  values, missing files, and server defaults alongside CLI maintenance modes.
- [ ] Test API denials for all roles, independent upload and deletion
  switches, resumed uploads, independent playlist creation, update and deletion,
  and media operations against overlapping playlist roots. Cover attempts to
  replace an existing playlist with only creation enabled. Verify permitted
  reads and service writes still work.
- [ ] Document the file location, settings, defaults, precedence, restart
  behavior and systemd/container setup. Include an example with uploads
  allowed and deletion disabled, plus a read-only media and playlist example.
