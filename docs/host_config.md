# Host configuration

ffplayout can load host-wide settings from `ffplayout.toml`. Settings for
channels, ingest, playlists and outputs are still edited through the web
interface and backed up with `--dump-config`.

ffplayout loads the first available file in this order.

1. `/etc/ffplayout/ffplayout.toml`
2. `ffplayout.toml` next to the executable
3. `ffplayout.toml` in the current working directory, including the repository
   root when running from there during development

Pass `--config /path/to/ffplayout.toml` to select a specific file. A missing
explicit file, invalid values and unknown keys cause a startup error. When
automatic discovery finds no file, ffplayout uses its normal defaults.

Where multiple sources support a setting, precedence is CLI, environment,
TOML, then built-in defaults. The packaged systemd unit starts ffplayout
without arguments. The web interface and API bind to `127.0.0.1:8787` by
default. The separate MoQ relay defaults to `0.0.0.0:8089`; set `moq.bind`
to `127.0.0.1:8089` to keep that listener local as well. For remote
access or container port publishing, set `server.listen` to an address
reachable from outside the host or container, such as `0.0.0.0:8787`.
In containers, mount the file at `/etc/ffplayout/ffplayout.toml`. An explicit
`--listen` overrides the file. A saved bind address does not turn a
maintenance command into a server invocation.

DEB and RPM packages create `/etc/ffplayout/ffplayout.toml` if no
configuration exists in the package's usual search locations. The file
contains commented options, so ffplayout uses its built-in defaults until
you enable a setting. Existing files are kept. The original template and
the nginx example are available under `/usr/share/ffplayout/` as
`ffplayout.toml.example` and `ffplayout.conf.example`.

## Upgrading from a release before 2.11

Host configuration was introduced in ffplayout 2.11. The package now
installs the default template if needed. If you skip 2.11 and upgrade from
an older release, copy any settings you want to keep from the previous
vendor unit into the TOML. In particular, the old packaged unit explicitly
bound the HTTP listener to `0.0.0.0:8787`. Set `server.listen` if you
still need a non-loopback listener. Existing systemd overrides remain
in place and supported CLI flags and environment variables still take
precedence over the TOML. On installations already migrated by 2.11,
the generated configuration and any listener drop-in remain in place.

## Reload during playout

On systemd, run `sudo systemctl reload ffplayout` after saving your changes.
The unit waits for ffplayout to report readiness before it accepts a reload.
For a directly started Unix service, send `SIGHUP` to its process. The reload
updates permissions, the upload size limit, the log level and trusted proxies without interrupting
playout. API requests started after the reload use the new permissions. An
upload already in progress uses them on its next chunk. The web interface
refreshes the displayed permissions when it regains focus and every 30
seconds while visible.

ffplayout reloads the file selected at startup. If startup found no file,
the first reload searches the normal locations and remembers the file it
finds. A missing selected file or any invalid value leaves the live settings
in place. Check the service journal for the result. The systemd reload
command reports signal delivery, and the journal reports validation and
application.

Other settings take effect on restart. These include the HTTP and MoQ bind
addresses, database settings, log destinations and rotation, device runtimes,
thread limits and diagnostics. The journal identifies changed settings that
are pending restart.

## Database

SQLite is the default. Existing configurations with `database.path` and
the `--db` and `DB` overrides continue to work.

To use PostgreSQL, create a dedicated database and give the ffplayout role
permission to create and modify tables in its default schema. Set the following
in the host TOML and restart ffplayout.

```toml
[database]
backend = "postgres"
url = "postgresql://ffplayout@db.example.org/ffplayout?sslmode=verify-full"
```

Set `PGPASSWORD` in the service environment if password authentication is
required. Protect the file if you include a password in the URL. Omit
`database.path` and the SQLite `--db` and `DB` overrides in PostgreSQL mode.
The PostgreSQL baseline requires PostgreSQL 13 or later.

ffplayout applies migrations on startup. To move settings between backends,
use `--dump-config` with the old backend and `--import-config` with a fresh
database on the new backend. Media and playlists stay on disk. Use PostgreSQL
backups for PostgreSQL databases. The automatic pre-migration file backup
applies to SQLite.

## Example

```toml
[server]
listen = "0.0.0.0:8787"
trusted_proxies = ["10.0.0.10", "10.0.0.11"]

[database]
backend = "sqlite"
path = "/usr/share/ffplayout/db/ffplayout.db"

[logging]
level = "info"
directory = "/var/log/ffplayout"
backup_count = 14
to_console = false
timestamp = false

[moq]
bind = "0.0.0.0:8089"

[uploads]
max_file_size_mib = 4096

[permissions.media]
upload = true
delete = false
move = false
create_directory = false

[permissions.playlists]
write = false
update = false
delete = false
```

In this example, operators with the appropriate role can upload media into
existing media folders. Set `upload = false` for read-only access to both media
and playlists. Omitted permissions default to `true`.

`uploads.max_file_size_mib` sets the maximum total size of each media upload
in MiB. It defaults to 4096 (4 GiB). Use 12288 for 12 GiB. The server checks
this limit when querying upload progress and accepting each chunk. If the limit
is lowered during an upload, the next request can be refused. The per-chunk
limit is 10 MiB.

`media.delete` covers files and folders, including recursive deletion.
`media.move` covers moves and renames. Playlist `write` allows creation,
`update` allows editing or replacing an existing playlist, and `delete`
allows removal. Import and save use the permission that applies to the target
file. Generation through the API or CLI creates new playlists and skips
existing files, so it requires `write`. Generation and creation with updates
disabled publish the completed file using an exclusive rename or a hard link.
If the filesystem supports neither, the operation returns an error and leaves
the destination untouched. Denials apply to every role. The API
returns HTTP 403 and the web interface disables affected controls. Media
operations respect saved and effective playlist paths across channels,
including command-line overrides. While playlist
permissions are restricted, an existing local playlist path cannot be
removed from protection by changing the channel's playlist path or deleting
the channel.

Reading, playback, HLS publication, recording and internal retention continue
to work under these permissions. For access by programs outside ffplayout, use
normal operating-system or mount permissions.

## Optional settings

| Section | Key | Existing environment override |
| --- | --- | --- |
| `server` | `listen`, `trusted_proxies` | `LISTEN`, `TRUSTED_PROXY` |
| `database` | `path` | `DB` (SQLite only) |
| `database` | `backend`, `url` | Host TOML |
| `logging` | `level`, `directory`, `backup_count`, `to_console`, `timestamp` | `LOG_LEVEL`, `LOGS`, `LOG_BACKUP_COUNT`, `LOG_TO_CONSOLE`, `LOG_TIMESTAMP` |
| `moq` | `bind`, `public_url` | `FFPLAYOUT_MOQ_BIND`, `FFPLAYOUT_MOQ_PUBLIC_URL` |
| `runtime` | `max_blocking_threads` | `MAX_BLOCKING_THREADS` |
| `diagnostics` | `process`, `timing`, `processing_bench_interval` | `FFPLAYOUT_PROCESS_DIAGNOSTICS`, `FFPLAYOUT_TIMING_DIAGNOSTICS`, `FFPLAYOUT_PROCESSING_BENCH_INTERVAL` |
| `devices` | `ndi_library`, `decklink_library` | `NDI_RUNTIME_DIR_V6`, `FFPLAYOUT_DECKLINK_LIBRARY` |

Keep `moq.public_url` unset for same-origin WebSocket playback. See the [MoQ
guide](moq.md) for a public WebTransport endpoint. The processing benchmark
interval is in seconds and requires the `processing-bench` feature. Device keys
take absolute shared-library paths. The NDI environment override continues to
take a directory. DeckLink uses the registered driver on Windows.

Setup tokens, SMTP credentials and allocator startup variables continue to use
their existing configuration mechanisms.
