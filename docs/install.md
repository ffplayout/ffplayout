### Install ffplayout

See [Host configuration](host_config.md) for startup settings and file operation permissions.

**Note:** This is the official and supported way.

ffplayout provides ***.deb** and ***.rpm** packages, which makes it easier to install and use, but there are still some steps to follow.

1. Download the latest ffplayout from the [release](https://github.com/ffplayout/ffplayout/releases/latest) page and place the package in the **/tmp** folder
2. Install it with `apt install /tmp/ffplayout_<VERSION>_amd64.deb`
3. Install FFmpeg 7.1+ runtime libraries and tools (`ffmpeg`, `ffprobe`, `libavcodec`, `libavformat`, `libavutil`, `libswscale`, and `libswresample`), or install FFmpeg to **/usr/local/**. For Windows you can use this shared [FFmpeg libraries](https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.1-latest-win64-gpl-shared-9.1.zip).
4. Start the service and complete first-time setup at **http://127.0.0.1:8787** on the server. For access from another machine, connect through your reverse proxy or configure `server.listen`. Setup creates the global settings and first global admin.
5. Use a reverse proxy for SSL before exposing ffplayout to the Internet.

Official Linux builds for glibc use mimalloc.

The setup page asks for a one-time setup token, including for browsers on the
same host. Until setup is completed there are no users, so the token proves
access to the server. The token appears in the console output at startup.

```bash
# systemd (`systemctl status` only shows the last lines)
journalctl -u ffplayout -b --no-pager | grep 'Setup token'

# Docker
docker logs <container> 2>&1 | grep 'Setup token'
```

The token is only written to the console (stderr), never to the log file. It is
new on every start and is only valid until the setup is completed. To set it
yourself, e.g. for automated deployments, use the `SETUP_TOKEN` environment
variable (at least 16 characters).

For a local-only installation, `--allow-local-setup-without-token` allows
loopback clients to complete setup without a token. Enable this flag only
when the listener is restricted to local access and no reverse proxy exposes it.

#### Reverse proxies and client addresses

Login rate limiting, file-access tokens and event-stream tickets are bound to the
client address. Forwarding headers (`X-Forwarded-For`, `X-Real-IP`) are only
trusted when the connection comes from a reverse proxy: loopback addresses are
always trusted, which covers nginx on the same host. For a proxy on another host
or container network, pass its address or network:

```bash
ffplayout -l 0.0.0.0:8787 --trusted-proxy 172.18.0.0/16
```

Several values can be separated by commas, or set with the `TRUSTED_PROXY`
environment variable. Requests from any other peer use the socket address and
cannot override it with headers.

The package installation creates a service user named **ffpu**. The configured
log, playlist, public, and storage directories must be writable by that user.

For headless installations, the interactive CLI setup remains available as an
alternative to the web setup:

```bash
sudo -u ffpu ffplayout -i
```

The web setup accepts directory paths only during the first initialization.
To change log, playlist, public, or storage paths later, run `ffplayout -i`
locally as the service user.

### Export and restore settings

`--dump-config` exports all persisted settings to `ffplayout.json` in the current
directory. It includes global settings, channels, outputs and encoding links,
recording settings, live inputs, source options, text presets, saved graphics
layers, users with password hashes, and channel permissions.

```bash
ffplayout --db /path/to/ffplayout.db --dump-config
```

**Keep exports private:** they contain credentials, including SMTP passwords,
notification tokens, stream URLs where configured, and user password hashes.
On Unix, export files are written atomically with permissions `0600`; an existing export at the same filename is replaced.

Restore into a **new database file**:

```bash
ffplayout --db ./restored.db --import-config ./ffplayout.json
ffplayout --db ./restored.db
```

The first command initializes the schema, validates the JSON format/version and
relationships, then imports all settings in one transaction. It exits without
starting playout or the web server. The dump format version controls compatibility
independently of database migration numbering. Turso exports use format
version 2. Imports also accept format version 1 from SQLite releases.
`ffplayout_version` records the application version that created the export; it
does not restrict imports. `schema_version` records the source migration
revision and is used to restore fields introduced after older SQLite exports.
Changes to settings structures still require explicit support in the importer.
Already configured databases are rejected,
even if they contain no users. No settings are merged with an existing installation.
Record IDs and their references are preserved, including channel IDs used in API
URLs.

The new installation retains its new authentication signing key. Sessions and
refresh tokens are excluded, so users must log in again. A complete export of an
initialized installation restores its setup status, so initial setup is not
required again.

Exports contain settings and paths, **not files**: copy playlists, media, logos,
fonts and external scripts separately, and check paths and permissions on the
target machine. Runtime playlist position and time shift are not restored.

The JSON format replaces the former TOML channel dumps. `--import-config` accepts
only the versioned JSON format. Keep a database backup when upgrading from a
release that used TOML dumps. The versioned JSON is independent of the
database engine.

### SQLite to Turso

Stop the service and keep a backup of the existing database. Use the previous
SQLite-based ffplayout release to export its settings. If the database is
older, bring it to the last SQLite release's schema before exporting.

```sh
/path/to/old/ffplayout --db /path/to/ffplayout.db --dump-config
/path/to/new/ffplayout --db /path/to/ffplayout-turso.db --import-config ffplayout.json
```

Run both commands as the ffplayout service user (normally `ffpu` on Debian)
from a directory it can write to. The target must be a fresh database. After
a successful import, set `database.path` in the host TOML to the new file
and restart the service.
The export preserves users, channels and settings. Users sign in again
because sessions are excluded. Playlists and media remain at their
configured paths. Keep the old binary and database for rollback, and
protect the JSON export because it contains credentials.

### macOS

The macOS desktop release does not include FFmpeg shared libraries. Install
FFmpeg separately with [Homebrew](https://brew.sh/):

```bash
brew install ffmpeg
```

Download and extract the desktop archive for your Mac from the
[ffplayout release page](https://github.com/ffplayout/ffplayout/releases/latest):
use `aarch64-apple-darwin` for Apple Silicon or `x86_64-apple-darwin` for an
Intel Mac. Start ffplayout from the extracted directory:

```bash
./ffplayout
```

The Homebrew FFmpeg package is separate software and is not part of the
ffplayout macOS release. Review the
[Homebrew formula information](https://formulae.brew.sh/formula/ffmpeg) and
[FFmpeg licensing information](https://ffmpeg.org/legal.html).

### Windows

The Windows release does not include FFmpeg DLLs. Install them separately:

1. Download and extract the Windows desktop archive from the [ffplayout release page](https://github.com/ffplayout/ffplayout/releases/latest).
2. Download the [BtbN FFmpeg 9.1 GPL shared build](https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-n9.1-latest-win64-gpl-shared-9.1.zip).
3. Extract the FFmpeg archive and copy all `*.dll` files from its `bin` directory into the ffplayout `bin` directory next to `ffplayout.exe`. Alternatively, add the extracted FFmpeg `bin` directory to the system `PATH`.
4. Start `bin\ffplayout.exe`.

FFmpeg is separate software and is not part of the ffplayout Windows release.
The selected BtbN build is GPL-enabled; review its included `LICENSE.txt` and
the [FFmpeg licensing information](https://ffmpeg.org/legal.html).

### Manual Install

**Note:** This is for advanced users only.

- Install FFmpeg 7.1+ runtime libraries and tools, or compile and install them to **/usr/local/**
- Download the latest archive from the [release](https://github.com/ffplayout/ffplayout/releases/latest) page
- Copy the ffplayout binary to `/usr/bin/`
- For optional host settings, copy **assets/ffplayout.toml.example** to `/etc/ffplayout/ffplayout.toml`
- For an nginx reverse proxy, use **assets/ffplayout.conf** as a server block example
- Create the folder `/var/log/ffplayout`
- Create the system user **ffpu**
- Give ownership of `/etc/ffplayout` and `/var/log/ffplayout` to **ffpu**
- Create the storage, playlist, and public directories selected during setup and make them writable by **ffpu**
- Copy **assets/ffplayout.service** to `/etc/systemd/system`
- Copy **assets/ffplayout.1.gz** to `/usr/share/man/man1/`
- Copy **assets/dummy.vtt**, **assets/logo.png** to `/usr/share/ffplayout/`
- Activate the service and run it: `systemctl enable --now ffplayout`
- Complete first-time setup at `http://127.0.0.1:8787` on the server. For access from another machine, use a reverse proxy or set `server.listen` in the [host configuration](host_config.md). Alternatively, run `sudo -u ffpu ffplayout -i` before starting the service.
