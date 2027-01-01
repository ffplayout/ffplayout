# API

The API is served by the main ffplayout process. With no command-line
arguments, ffplayout starts the API and frontend on
`http://127.0.0.1:8787`. Set a different address with `--listen` / `-l`:

```bash
ffplayout --listen 127.0.0.1:8787
```

Error bodies are not uniform: authentication handlers commonly return an object
such as `{ "detail": "Incorrect credentials!" }`, while application errors
usually return a JSON string such as `"Access denied"`. Framework rejections
(for example, an invalid JSON body) can use a different response format. Check
the HTTP status first and do not assume every error has a `detail` field.

Unless noted otherwise, `/api` endpoints require:

```http
Authorization: Bearer <ACCESS_TOKEN>
```

`{id}` means a channel ID unless the endpoint identifies another resource
(for example, `/api/user/{id}`). Channel-scoped requests are available only
to users assigned to that channel, unless they are a global admin.

## Authentication and setup

These endpoints do not use a bearer token.

| Method | Endpoint | Request / response |
| --- | --- | --- |
| `POST` | `/auth/login` | `{ "username": "...", "password": "..." }`. Returns `{ "access": "...", "refresh": "..." }`, or a verification message when two-factor authentication is required. |
| `POST` | `/auth/verify` | `{ "username": "...", "code": "123456" }`. Returns access and refresh tokens. Verification codes expire after five minutes. |
| `POST` | `/auth/refresh` | `{ "refresh": "..." }`. Rotates it and returns a new `{ "access": "...", "refresh": "..." }` pair. |
| `POST` | `/auth/logout` | `{ "refresh": "..." }`. Revokes the complete refresh-token family for the session. |
| `GET` | `/api/setup` | Reports whether first-time setup is required. |
| `POST` | `/api/setup` | Completes first-time setup. It works only while no user exists; directory paths must be absolute, writable by the service process, and cannot be protected system paths. |

Access tokens are valid for 45 minutes and refresh tokens for 14 days. Refresh
tokens are single-use: each successful refresh replaces the submitted token.
Reusing an already rotated token revokes the complete token family and requires
a new login.

```bash
curl -X POST http://127.0.0.1:8787/auth/login \
  -H 'Content-Type: application/json' \
  --data '{"username":"admin","password":"<PASSWORD>"}'
```

Example first-time setup:

```bash
curl -X POST http://127.0.0.1:8787/api/setup \
  -H 'Content-Type: application/json' \
  --data '{
    "username":"admin", "mail":"admin@example.invalid", "password":"<PASSWORD>",
    "two_factor":false, "logs":"/var/log/ffplayout",
    "playlists":"/var/lib/ffplayout/playlists",
    "public":"/var/lib/ffplayout/public", "storage":"/var/lib/ffplayout/media",
    "shared":false, "smtp_server":"", "smtp_user":"", "smtp_password":"",
    "smtp_starttls":false, "smtp_port":465
  }'
```

The JWT `secret` is neither exposed nor accepted by the API.
Global setup directory paths cannot be changed through `/api/global`; change
them later locally with `ffplayout -i`. Channel-specific `public`, `playlists`
and `storage` paths can be changed by a global admin through
`PATCH /api/channel/{id}`. Setup, channel and enabled recording destinations
are checked for write access before the corresponding settings are saved.

## Roles

`GA` means global admin, `CA` means channel admin, and `U` means user. All
listed authenticated endpoints also enforce the channel assignment where an
`{id}` is present.

| Access | Meaning |
| --- | --- |
| `GA` | Global admin only |
| `GA, CA` | Global or channel admin |
| `GA, CA, U` | Any authenticated role with access to the target channel |

## Channel and global settings

| Method | Endpoint | Access | Description |
| --- | --- | --- | --- |
| `GET` | `/api/channel/{id}` | `GA, CA, U` | Read one channel. |
| `PATCH` | `/api/channel/{id}` | `GA, CA` | Update a channel. Only a global admin may change its `public`, `playlists`, or `storage` paths. |
| `POST` | `/api/channel` | `GA` | Create a channel. |
| `DELETE` | `/api/channel/{id}` | `GA` | Delete a channel. |
| `GET` | `/api/channels` | `GA, CA, U` | List channels available to the current user. |
| `GET` | `/api/global` | `GA` | Read editable global SMTP and HTTP push settings. Secrets are represented only by `smtp_password_set` and `notification_token_set`. |
| `PUT` | `/api/global` | `GA` | Update SMTP and HTTP push settings. Omit a secret or send an empty value to retain its current value. |

## Playout configuration and capabilities

| Method | Endpoint | Access | Description |
| --- | --- | --- | --- |
| `GET` | `/api/playout/config/{id}` | `GA, CA, U` | Read the complete `PlayoutConfig`. |
| `GET` | `/api/permissions` | Authenticated | Effective host permissions for media and playlist operations. See [host configuration](host_config.md). |
| `GET` | `/api/playout/inputs/{id}/{backend}` | `GA, CA` | Discover NDI or DeckLink capture sources as `[id, name]` pairs. Use `ndi` or `decklink` for `backend`. |
| `PUT` | `/api/playout/config/{id}` | `GA, CA` | Replace the complete `PlayoutConfig`. Use the response from `GET` as the request shape. The response contains `requires_restart`. Mail, notification, volume, program-logo and graphics-cache changes are runtime-safe; supported ingest policy/name updates and compatible output updates can also apply without restarting. Other changes may require a restart. Scoped `?scope=ingest`, `?scope=logo` and `?scope=graphics_cache` requests retain unrelated fields; see below. |
| `PATCH` | `/api/playout/config/{id}/audio` | `GA, CA` | Update the supplied fields of `PlayoutConfig.audio`. Volume and dynamics parameters apply during playout. With `?restart_if_running=true`, a supplied `loudness_scope` restarts playout when it differs from the running scope. Stopped channels stay stopped. The response contains the complete `audio` object and `requires_restart` for any restart still needed. The server derives `loudness_enable` from `loudness_scope`. |
| `GET` | `/api/playout/outputs/{id}` | `GA, CA, U` | List configured outputs for the channel. |
| `POST` | `/api/playout/outputs/{id}/{output}/retry` | `GA, CA` | Request reconnection of a failed output destination. No body; returns `true` when accepted. Returns HTTP 409 when the channel is not running or no failed destination can be retried. Acceptance does not mean reconnection has completed. |
| `GET` | `/api/playout/codecs/{id}` | `GA, CA, U` | List supported codecs for HLS, RTMP, SRT, UDP, and custom outputs, including compatible hardware encoders and their curated encoder-setting schema. |
| `GET` | `/api/text/fonts` | `GA, CA, U` | List available font families. |

Scoped configuration updates use the same `PlayoutConfig` request shape as a
full update:

- `?scope=ingest` changes only `ingest` and `logging.ingest_level`.
- `?scope=logo` changes only the program-logo fields in `processing`.
- `?scope=graphics_cache` changes only `processing.graphics_cache_mib`.

See [live ingest](live_ingest.md) and [graphics control](graphics_control.md)
for runtime behavior and the individual graphics settings.

`PUT /api/playout/config/{id}` validates output mode, codecs, HLS subtitle
settings, text preset references, and volume before persisting the change.
Video settings are submitted as `output.video_options`: a string map whose
allowed keys, values, numeric bounds, defaults, and visibility conditions are
provided with the selected video codec by `GET /api/playout/codecs/{id}`.
Audio encoder settings use `output.audio_options` and, for dedicated recording
encoding, `recording.audio_options`. Both are string maps and remain empty by
default so FFmpeg retains its codec defaults. FFmpeg audio-encoding AVOptions
can be submitted through the advanced editor. Options managed by ffplayout,
including bitrate, sample rate, channel layout and time base, cannot be
overridden. FFmpeg validates every remaining name and value
before the configuration is stored, so unsupported options cannot cause a
delayed failure during the next output restart.

Network stream transports use the separate `output.protocol_options` string
map. ffplayout validates its names and values for the RTMP, SRT, UDP, or custom
URL transport and merges accepted values with its enforced I/O timeout when the
output is opened. The map is rejected for HLS, desktop, and local-file outputs.
Values such as SRT passphrases are stored and returned unchanged by these
authenticated endpoints.

For each Stream output, `forward_listener_id` selects a saved live listener
in the same channel. A null listener ID selects the playout program.
`forward_mode` accepts `"auto"`, `"copy"`, or `"transcode"`. Forwarding changes
apply at runtime and can use RTMP, SRT, or UDP destinations.
See [Forwarding a live ingest](output.md#forwarding-a-live-ingest).

`output.metadata_options` is a separate string map of global container tags,
such as `title`, `copyright`, `service_name`, or `service_provider`. Tag names
and values are validated for safe length and characters before saving. They
are applied to the FFmpeg output context before its header is written, not as
muxer or transport options. Whether a tag is retained or visible depends on
the selected output format. Desktop output does not accept container metadata.

For `output.mode: "stream"`, `output.stream_type` also accepts `"custom"`.
Set `output.stream_format` to an FFmpeg output format such as `"decklink"` and
`output.stream_url` to its target, for example a DeckLink device name. The
format must be available in the FFmpeg libraries linked by ffplayout; FFmpeg
performs the final device and codec compatibility check when the playout opens.
Uncompressed video codecs such as `rawvideo` and lossless audio codecs such as
`pcm_s16le` do not use bitrate settings.

## Playout control

| Method | Endpoint | Access | Request body |
| --- | --- | --- | --- |
| `POST` | `/api/control/{id}/text` | `GA, CA, U` | A `TextPreset` object. Send an empty `text` with `use_filename: false` to clear the overlay. |
| `POST` | `/api/control/{id}/playout` | `GA, CA, U` | `{ "control": "back" \| "next" \| "reset" }` |
| `PUT` | `/api/control/{id}/audio` | `GA, CA` | `{ "volume": 0.0 }`, from `0.0` through `1.5`. |
| `PUT` | `/api/control/{id}/ingest` | `GA, CA, U` | `{ "listener_id": 1, "session": "<SESSION>", "active": true }`. Select a ready live input; use `active: false` to end the selection. Returns `"Success"` when accepted. |
| `GET` | `/api/control/{id}/media/current` | `GA, CA, U` | Read the current media and playout state. |
| `POST` | `/api/control/{id}/process` | `GA, CA, U` | `{ "command": "status" \| "start" \| "stop" \| "restart" }` |

During an active live ingest, `back`, `next`, and `reset` return HTTP 200 with
`{ "operation": "ignored", "reason": "live_ingest_active" }`. They do not change
the playlist position or time shift and are not queued for later execution.
Process stop and restart remain available. The `ingest` field in current-media
responses and playout events indicates an actual live takeover, not merely a
listener waiting for a connection.

Current-media responses and events from running playouts also report `volume`,
the runtime playout volume as a number (`1.0` is unity gain). In playlist mode
they include `playlist_date`, the date of the playlist file in use.

Manual ingest selection requires automatic takeover to be disabled for that
listener and the current listener's `session` token from `ingest_inputs` in
the playout SSE events. Automatic-mode listeners, stale sessions, unavailable
inputs and attempts while the channel is stopped return HTTP 409. Ending a manual
selection does not disable or disconnect the listener. See
[manual live takeover](live_ingest.md#manual-live-takeover).

Each enabled listener in `ingest_inputs` includes `listener_phase`. Values are
`opening` (opening the listener or waiting for an input in FFmpeg's blocking
open call), `connecting` (publisher accepted or capture device opened),
`retrying` (waiting to retry), and `stopped`. Use `ready` to identify a listener
with playable video and `ingest` with `ingest_listener_id` to identify the on-air
input. `last_error` is null or one of `unavailable`, `address_in_use`,
`open_failed`, `read_failed`, and `startup_timeout`. A device backend missing
from the current build reports `stopped` with `unavailable`. Error codes contain
no source URL or credentials.

```bash
curl -X POST http://127.0.0.1:8787/api/control/1/process \
  -H 'Authorization: Bearer <ACCESS_TOKEN>' \
  -H 'Content-Type: application/json' \
  --data '{"command":"restart"}'
```

## Graphics control (experimental)

| Method | Endpoint | Access | Description |
| --- | --- | --- | --- |
| `GET` | `/api/graphics/{id}` | `GA, CA, U` | Read `revision`, channel `running` state, the program `canvas`, and manual layer settings and status. |
| `POST` | `/api/graphics/{id}` | `GA, CA, U` | Send a graphics action with the latest `revision`. Returns `{ "revision": <NEW_REVISION> }`. |

Actions are `save`, `take`, `update`, `start`, `stop`, `visibility`, `schedule`, `clear` and
`clear_all`. Commands with an outdated revision return HTTP 409. For example,
`{ "action": "stop", "revision": 4, "layer": 1 }` stops layer 1 using revision 4.
Read the current revision before sending a command; the example revision is
not a fixed value. Save/Take requests include the layer's `name` and `settings`.
See [graphics control HTTP API](graphics_control.md#http-api) for action
payloads, persistence, preparation limits and layer-state semantics, and
[playlist graphics](playlist_graphics.md) for clip-local graphics actions.

## Playlists and programme data

| Method | Endpoint | Access | Description |
| --- | --- | --- | --- |
| `GET` | `/api/playlist/{id}?date=YYYY-MM-DD` | `GA, CA, U` | Read a playlist. |
| `GET` | `/api/playlist/{id}?active=true` | `GA, CA, U` | Read the active infinite playlist and its loop start in Unix milliseconds. |
| `POST` | `/api/playlist/{id}` | `GA, CA, U` | Save a complete playlist JSON document. |
| `POST` | `/api/playlist/{id}/generate/{date}` | `GA, CA, U` | Generate and save a playlist. Body is optional: `{ "paths": ["..."], "shuffle": true, "template": { ... } }`. |
| `DELETE` | `/api/playlist/{id}/{date}` | `GA, CA, U` | Delete a playlist. |
| `GET` | `/api/program/{id}` | `GA, CA, U` | Read programme items. Optional `start_after` and `start_before` query parameters accept local ISO date-times. |
| `GET` | `/api/log/{id}` | `GA, CA, U` | Read a log. Optional query parameters: `date`, `timezone`, `download`. |
| `GET` | `/api/system/{id}` | `GA, CA, U` | Read system statistics for the channel. |

For a local infinite playlist directory, `active=true` selects the newest
playlist dated on or before the current broadcast day. Use the returned
`date` when saving changes to that file. If no file is available, the
response contains an empty program dated for the current broadcast day.
A configured local JSON file remains the target for reading and saving.
Playlist saves atomically replace the file and follow any configured symbolic
link. On Linux and macOS, the replacement preserves owner, group, permissions
and access ACLs. The save returns a conflict if those settings cannot be
preserved or the target has multiple hard links. Use symbolic links to share
the same file across several dates.

Playlist items identify advertisements with `"ad": true`. The field is omitted
for regular content and defaults to `false` when absent. For compatibility,
playlist input may still contain `"category": "advertisement"`; the server
reads it as `"ad": true` and only serializes the new field. Programme responses
expose the resolved state as an `ad` boolean.

### Playlist source options

The playout configuration API stores channel defaults under `source`.
A playlist item can override those defaults for its main `source` via
`input_options`. The two objects use the same structure. For example, a single
RTSP clip can request TCP with the following fields.

```json
{
  "source": "rtsp://camera.example/live",
  "input_options": {
    "demuxer_options": { "rtsp_transport": "tcp" }
  }
}
```

Per-key clip settings take precedence over applicable channel defaults. An
empty or omitted clip object inherits those defaults. Timeouts are managed by
ffplayout. The separate `audio` path and browser preview use their existing
input paths.

For local file selection, send `input_options` to `POST /api/file/{id}/media-info`
to probe with the same options as playout. Send an empty object to use only
channel defaults. An omitted field uses the ordinary file probe.

For UDP and SRT, an option already set in the source URL takes precedence
over a channel default. A conflicting clip override is rejected. The
`fifo_size` setting in the channel and clip editors is limited to 16 MiB
(89,240 units of 188 bytes).

Probe settings are capped at 64 MiB for `probesize`, 30,000,000 microseconds
of media for `analyzeduration`, and 25,000 for `max_probe_packets`. These
limits apply to channel defaults and clip overrides. When saving a playlist,
invalid input options return HTTP 400 with `code: "invalid_input_options"`,
a zero-based `clip_index`, and a `detail` message.

Supported keys are grouped by their FFmpeg layer and applicable inputs.

| Layer | Applies to | Keys |
| --- | --- | --- |
| Protocol | HTTP and HTTPS | `reconnect`, `reconnect_on_network_error`, `reconnect_delay_max`, `reconnect_max_retries` |
| Protocol | UDP | `buffer_size`, `fifo_size`, `overrun_nonfatal` |
| Protocol | SRT | `latency`, `rcvlatency`, `peerlatency`, `tlpktdrop` |
| Demuxer | All sources | `probesize`, `analyzeduration`, `max_probe_packets` |
| Demuxer | RTSP | `rtsp_transport` (`tcp` or `udp`) |
| Demuxer | MPEG-TS files and HTTP(S) URLs with a TS extension, or explicitly selected MPEG-TS | `scan_all_pmts` |

For sources without a TS extension, a clip can explicitly select
`"format": "mpegts"` in `demuxer_options` where applicable. A clip option
incompatible with the clip's source is rejected. FFmpeg build support and
valid value ranges are checked without opening the source. When an input is
opened, ffplayout checks that FFmpeg consumed the selected options.

### Database playlists

When a channel uses database playlists, the playlist response includes
`revision`, `blocks` (IDs and titles), and per-clip `item_id`, `block_id`,
`media_file_id` and `audio_file_id` where present. Saving returns the new
`revision`. Send the revision you loaded when updating a day or as the
`revision` query parameter when deleting it. A stale revision yields HTTP
409. Create a day with no revision. The referenced media belongs to the
channel and supplies the current playable path. When saving a clip with
paths and no catalog IDs, the server matches its video and external audio
paths against the channel's catalog. Missing video and external audio have
separate `missing` and `missing_audio` warnings. Archived items carry
`media_archive_id` or `audio_archive_id` in place of the corresponding catalog
ID. Preserve these IDs when saving unless you are replacing the source.
The original path and planned timing remain available. Playback uses the
existing missing-source handling until the media is restored or replaced.

Playback uses the channel's selected playlist storage, including at the
broadcast day boundary. In database mode the player checks the revision
between clips. It never falls back to a JSON file for a missing day.
Switching storage leaves existing days in their original backend.

Use `GET /api/playlist/{id}?date=YYYY-MM-DD&portable=true` to export a
database day as a flat playlist with playable paths. To import a portable
playlist into a database channel, send one `.json` file as multipart data
to `PUT /api/file/{id}/import?file=day.json&date=YYYY-MM-DD`. The request
selects the channel and target date. The importer looks for the complete
clip sequence in the day, including trims, audio, graphics and input options.
If the end of the day matches the beginning of the upload, only the remaining
clips are appended. Repeated clips within the upload keep their own slots.
Existing items and blocks stay in place. New items are ungrouped.

The importer links video and external audio by their exact path in the
channel's catalog. Paths may be relative to storage or absolute under its
root. URLs and unmatched paths remain direct sources. A repeat upload can
add missing catalog links. An unchanged import keeps the same revision.

For file-backed channels the upload endpoint reads text or M3U lists.
Place daily JSON files in the playlist directory or save the day via
`POST /api/playlist/{id}`.

### Weekly schedule templates

| Method | Path | Purpose |
| --- | --- | --- |
| `GET`, `PUT` | `/api/schedule/{id}/templates` | List or save named templates. Supply `id: 0` and an empty revision to create one. Updates include the current template revision. |
| `DELETE` | `/api/schedule/{id}/templates/{template}?revision=…` | Delete a template without changing its generated playlists. |
| `POST` | `/api/schedule/{id}/preview` | Submit a date, template name, slots, current draft program and optional `repeat_days`. Returns only the proposed additions, block definitions and slot notices. |
| `GET` | `/api/schedule/{id}/recent-media?date=YYYY-MM-DD&days=7` | List catalog IDs from completed airings during the repeat interval and from upcoming days planned before the requested day. With `with_episodes=true`, return `{ "ids": [...], "latest": { "series ID": { "season": 1, "episode": 2 } } }`. The last episode per series includes missing and archived files. |

A template slot has `weekday` (Monday is 1), `title`, `minutes`, an optional
local `fixed_start`, a `selector` and optional `shuffle`. Selectors are
`{"kind":"series","id":12}`, `{"kind":"category","id":5}`,
`{"kind":"folder","path":"Interviews"}` and `{"kind":"search","query":"News"}`.
A fixed start belongs to the broadcast day; a start before the day boundary
uses the following civil date. The preview can add a filler interval for an
otherwise unoccupied period. Notices identify overlaps, gaps or folds in local
time, and slots with insufficient media.

## Files

All file-management endpoints require `GA, CA, U` access to the channel.
Paths are resolved below the channel storage root; parent-directory traversal is
rejected.

| Method | Endpoint | Request body or query |
| --- | --- | --- |
| `POST` | `/api/file/{id}/browse` | `{ "source": "", "folders_only": false }` |
| `POST` | `/api/file/{id}/browse-selection` | `{ "source": "folder/clip.mp4", "initial": true }`. List paths for a file/folder picker, without the media-extension filter. |
| `POST` | `/api/file/{id}/media-info` | `{ "source": "folder/clip.mp4" }`. Inspect a selected local file; returns duration and optional video dimensions. |
| `POST` | `/api/file/{id}/create-folder` | `{ "source": "folder" }` |
| `POST` | `/api/file/{id}/rename` | Rename or move a file/folder: `{ "source": "old", "target": "new" }` |
| `POST` | `/api/file/{id}/remove` | `{ "source": "file.mp4", "recursive": false }` |
| `GET` | `/api/file/{id}/upload?path=folder&file_name=clip.mp4&size=1234&batch_id=<ID>` | Returns already received byte ranges for a resumable upload |
| `PUT` | `/api/file/{id}/upload?path=folder` | Chunked `multipart/form-data` upload |
| `PUT` | `/api/file/{id}/import?file=list.m3u&date=YYYY-MM-DD` | `multipart/form-data` with a file field |
| `POST` | `/api/file/{id}/catalog-import` | `{ "source": "folder/clip.mp4" }` or a directory path. Starts a catalog import and returns its job ID as a JSON string. |
| `GET` | `/api/file/{id}/catalog-import` | Returns the requesting user’s latest job ID for the channel, or JSON `null`. |
| `GET` | `/api/file/{id}/catalog-import/active` | Returns the requesting user’s active job as `{ "id": "...", "after": 0 }`, or JSON `null`. The cursor replays at most five recent records before continuing live. |
| `GET` | `/api/file/{id}/catalog-import/{job}?after=0` | SSE stream of file results for the job. |
| `DELETE` | `/api/file/{id}/catalog-import/{job}` | Requests cancellation of a running job. |
| `GET` | `/api/file/{id}/catalog?search=&offset=0` | Channel media files, up to 50 at a time. Returns the filtered `total` and `page_size`. Search matches file name, display name, or folder. |
| `GET` | `/api/file/{id}/catalog-sources` | List sources for the channel with their display names, storage-relative paths, and counts of available files. Use `source_id` to filter catalog results. |
| `PUT` | `/api/file/{id}/catalog-sources/{source}` | Channel administrators can update the source display `name`. The directory and associated files retain their paths. |
| `GET` | `/api/file/{id}/catalog/{file}` | File metadata, preview paths, and assigned attributes and entries. `sprite_vtt` is the storage-relative storyboard path when available. `created_at` is the filesystem creation time in Unix milliseconds, with import time as fallback. Older entries may have a null date until reimported. |
| `PUT` | `/api/file/{id}/catalog/{file}` | Update `name` and `description`, with optional `attributes` keyed by field ID, `entries` keyed by type ID, and an `episode_assignment` with `series_id`, `season`, and `episode`. Use `category_assignment: {"category_id": 12}` to assign a category, or `null` inside the object to clear it. All changes are saved together. |
| `GET` | `/api/file/{id}/catalog/{file}/usage` | Returns database playlist references, their offset from broadcast start, whether the file supplies external audio and whether it appears in airing history. |
| `DELETE` | `/api/file/{id}/catalog/{file}` | Remove the catalog entry and clean up unreferenced previews. Database playlists and airing history block removal. The media file remains on disk. |
| `POST` | `/api/file/{id}/catalog/{file}/filename-rules` | An empty object previews changes without saving. Send the resulting list as `confirmed` to apply those changes. |
| `PUT` | `/api/file/{id}/catalog/bulk-attribute` | Apply an `attribute_id` and typed `value` to up to 100 file IDs in `files`. Use `null` to clear the value. |
| `GET`, `POST` | `/api/file/{id}/catalog-categories` | List or create channel categories. Send `name` and `ui_color` (`#RRGGBB`) when creating one. |
| `PUT`, `DELETE` | `/api/file/{id}/catalog-categories/{category}` | Edit or remove a category. Removal clears its links and retains the media files. |
| `GET`, `POST` | `/api/file/{id}/catalog-series` | List series or create a series with `name` and optional `description`. |
| `PUT`, `DELETE` | `/api/file/{id}/catalog-series/{series}` | Edit or remove a series. Removal clears the series links while retaining the media files. |
| `POST` | `/api/file/{id}/catalog-series/map` | Assign series from an existing `attribute_id` to unassigned catalog files. Returns the assigned count and ambiguous file IDs. |
| `GET`, `POST` | `/api/file/{id}/catalog-entries/{type}` | Search entries with `search` and `offset`, or create a shared entry with `values` and `position`. Entry creation requires global administrator access. |
| `PUT`, `DELETE` | `/api/file/{id}/catalog-entries/{type}/{entry}` | Global administrators can update values and ordering or delete a shared entry and its assignments. |
| `GET` | `/api/file/{id}/catalog-excluded-folders` | Channel and global administrators can read the reserved and configured import exclusions. |
| `PUT` | `/api/file/{id}/catalog-excluded-folders` | Save additional storage-relative folder paths as a JSON array. Exclusions also apply to descendants and direct imports. Within a folder name, `*` matches any number of characters and `?` matches one character. |
| `GET` | `/api/file/{id}/catalog-filename-rules` | Read the channel’s ordered filename rules as a channel or global administrator. |
| `PUT` | `/api/file/{id}/catalog-filename-rules` | Replace the channel’s rules with a JSON array, or clear them with `[]`. Invalid patterns and unknown capture targets are rejected. |
| `POST` | `/api/file/{id}/catalog-attributes/fields` | Global administrators create a field with `key`, `name`, `input_type`, and optional `options`. Returns the definition ID. |
| `POST` | `/api/file/{id}/catalog-attributes/types` | Global administrators create a structured type with `key`, `name`, and an array of `fields`. Returns the definition ID. |
| `PUT` | `/api/file/{id}/catalog-attributes/fields/{attribute}` | Global administrators update the field definition. Renaming the key updates filename rules. |
| `PUT` | `/api/file/{id}/catalog-attributes/types/{attribute}` | Global administrators update the type and its fields. Use `previous_key` for renamed fields and `removed_fields` for explicit deletions. Stored entry values and filename rules follow the changes. |
| `DELETE` | `/api/file/{id}/catalog-attributes/{kind}/{attribute}` | Global administrators can delete a definition, its values and associations, and references in filename rules. |
| `GET` | `/api/file/{id}/catalog-attributes` | Attribute field and structured type definitions. |
| `GET` | `/api/file/{id}/catalog-attributes/fields/{attribute}` | Field definition and its options. |
| `GET` | `/api/file/{id}/catalog-attributes/types/{attribute}?offset=0` | Structured type and its paginated entries. Global administrators see all entries; other users see entries linked to files in the channel. |
| `POST` | `/api/file/{id}/access-token` | `{ "filename": "folder/file.mp4" }` |

Catalog changes require channel or global administrator access. Catalog imports
also require permission to create media directories. Set `force: true` to read
the file fingerprint again, or `regenerate_previews: true` to regenerate the
poster and storyboard of a single file while keeping editorial values. The new
poster uses a random position when the video duration is known.

Combine catalog search with `series_id`, `category_id`, `entry_id`, `attribute_id`,
`attribute_value`, `min_duration_ms`, `max_duration_ms`, `available`,
`validation_status` (`unknown`, `valid`, or `issues`), and `duplicates`.
Use `episode_order=true` to sort by season and episode before applying pagination. Filters apply before pagination. Duplicate candidates have the same size and
sampled fingerprint and still need manual review.

The default catalog lists available files. Use `available=false` for missing
entries or `archived=true` for read-only historical snapshots. Archive IDs
are separate from file IDs and cannot be used with file editing endpoints.

Subscribe to import results with a bearer token. Each SSE event has a
numeric ID and contains a JSON object with `status`, `path`, and an optional
`detail`. File results use `imported`, `updated`, `moved`, `missing`, `restored`, `skipped`,
`removed`, or `failed`. For `moved`, `path` contains the new path and
`detail` contains the previous path. A `missing` result identifies a file
absent from storage whose catalog entry was retained.
Once scanning completes, a `started` event reports `current: 0` and the
`total` number of work items. File results include the same total and the
number processed so far, including failures.

After a successful folder scan, a unique old and new path with the same size
and sampled hash can be relinked. Ambiguous moves remain available for review.
Cleanup is limited to the scanned folder and requires accessible storage.
A single-file import does not reconcile the folder. Catalog operations never
scan or rewrite JSON playlist files. Database references remain protected
even if the channel currently uses JSON playlists.

Missing files without database references are removed. A database playlist
or airing history reference keeps the missing entry for seven days from
the first confirmed absence. The next successful scan after that period
archives its metadata and transfers the references. If different content
appears at the missing path during this period, the old references are
archived immediately. Removal and archival clean up unused preview files.
Known absences are excluded from subsequent progress totals and alerts.
Importing the original file again restores a unique archive match in the
same channel by path, size and sampled hash and emits `restored`.

Cancellation stops new work and leaves committed
changes in place. A cancelled job emits `cancelled` before `finished`.
A final `finished` event ends the stream. Pass the last event ID as `after` to
resume without replaying it. Jobs and their events are held in memory.

Import checks whether the primary video and audio tracks can start decoding.
A video without audio, a playback problem, or a difference of more than four
seconds between known audio and video durations is reported in the SSE
event's `detail`. If both tracks exist but their durations are unknown, the
import reports that it could not compare them. Catalog files retain these
results in `validation_issues`; validation findings can accompany a successful
catalog import.

For a single video, add `"random_thumbnail": true` to the POST body to choose
a random frame for its WebP thumbnail. If the file needs importing or its
storyboard needs repair, the same job handles that too.

The selection endpoints accept paths relative to the storage root or absolute
paths inside that root. Paths outside the root and parent traversal are
rejected. `browse-selection` returns `path`, `breadcrumbs`, `folders`, `files`,
`selected_path` and `fallback`. Entries contain `name` and an absolute `path`;
files also have a `size` in bytes. Hidden entries are omitted. `source` defaults
to an empty string (the storage root), and `initial` defaults to `false`.
With `initial: true`, a file opens its parent directory and sets `selected_path`;
a missing path falls back to its nearest existing directory inside the root
and sets `fallback: true`. Subsequent navigation should use `initial: false`.

`media-info` returns `{ "duration": 12.5, "source_duration": 12.5,
"width": 1920, "height": 1080 }`. Durations are in seconds. If a positive
source duration is unavailable, `duration` defaults to 10 seconds and
`source_duration` is `null`; unavailable dimensions are also `null`.

The upload status response is `{ "received_ranges": [[start, end], ...] }`.
Each `PUT` request contains `fileName`, `start`, `end`, `size`, `batch_id`, and
`chunk` fields. A batch ID identifies concurrent attempts in the running
process. Incomplete data is stored as `<filename>.uploading` with resumable
metadata next to it; the final filename only becomes visible after all byte
ranges have been written successfully.

`POST /api/file/{id}/access-token` returns `{ "access": "...",
"expires_in_seconds": 900 }`. It creates a single-file token bound to the
request IP address and channel. It can be used for browser media previews:

```bash
curl 'http://127.0.0.1:8787/file/1/folder/file.mp4?access=<ACCESS_TOKEN>'
```

`GET /file/{id}/{filename}` also accepts a normal bearer token and supports a
single HTTP `Range` request for seeking. When the path comes from the catalog,
send `"storage_relative": true` in the token request and add
`storage_relative=true` to the file URL. This preserves directory names that
match the storage root's own name.

## Text presets and users

| Method | Endpoint | Access | Description |
| --- | --- | --- | --- |
| `GET` | `/api/presets/{id}` | `GA, CA, U` | List presets for a channel. |
| `POST` | `/api/presets/{id}` | `GA, CA, U` | Create a `TextPreset`. The channel is taken from the path. |
| `PUT` | `/api/presets/{channel}/{preset}` | `GA, CA, U` | Update a `TextPreset`. |
| `DELETE` | `/api/presets/{channel}/{preset}` | `GA, CA, U` | Delete a preset. |
| `GET` | `/api/user` | `GA, CA, U` | Read the current user. |
| `PUT` | `/api/user/{id}` | Self or `GA` | Update a user. Only a global admin can change channel assignments or two-factor settings. |
| `GET` | `/api/user/{id}` | `GA` | Read a user by ID. |
| `DELETE` | `/api/user/{id}` | `GA` | Delete a user. |
| `POST` | `/api/user` | `GA` | Create a user. |
| `GET` | `/api/users` | `GA` | List users. |

## Server-sent events

SSE connections use a short-lived UUID instead of sending a bearer token in a
browser `EventSource` URL.

1. `POST /api/generate-uuid` with a bearer token. It returns `{ "uuid": "..." }`.
2. Optionally validate it with `GET /data/validate?uuid=<UUID>`.
3. Connect to `GET /data/event/{id}?endpoint=playout&uuid=<UUID>` or
   `GET /data/event/{id}?endpoint=system&uuid=<UUID>`.

Add `audio_meter=true` to a playout event URL to request audio-meter updates.

The UUID expires after 30 minutes and is bound to the request IP address.

## MoQ preview

| Method | Endpoint | Access | Description |
| --- | --- | --- | --- |
| `GET` | `/api/moq/capabilities` | Public | Reports `{ "available": true }` for MoQ integration. This does not guarantee that a channel output or relay is running. |
| `GET` | `/api/moq/config?channel={id}` | `GA, CA, U` | Obtain private playback configuration and a playback ticket for an enabled MoQ output. Enforces channel access. |
| `GET` | `/moq/config?channel={id}` | Public, when enabled for the channel | Obtain public playback configuration. Returns HTTP 404 when public access is disabled. |
| `GET` | `/moq/relay?channel={id}&ticket=<TICKET>` | Playback ticket, or enabled public access | WebSocket upgrade to the MoQ relay. Public playback can omit `ticket`. |

Bootstrap responses contain `broadcast`, `relay_url`, `relay_port`, `delay_ms`, `canvas_2d`
and `ticket` (`null` for public playback). An unavailable relay returns HTTP
503. Private bootstrap responses must not be cached; obtain a fresh ticket
when reconnecting. See [MoQ program preview](moq.md) for output
configuration, relay transports and access control.

## Public HLS files

HLS playlists, segments, and WebVTT files are public and do not use bearer
authentication:

```text
/public/{channel-id}/live/{playlist-or-segment}
```

For example, the default HLS master playlist of channel 1 is normally:

```text
http://127.0.0.1:8787/public/1/live/master.m3u8
```

Use nginx or another web server for production HLS delivery. The built-in route
is appropriate for previewing and simple deployments.

## XMLTV programme guide

Channel and global admins can enable **Publish EPG (XMLTV)** in **Settings →
General → Playlist** for a channel using database playlists in playlist mode.
The setting defaults to off. Save to apply changes immediately without restarting
playout or the service. The settings page shows the feed URL and a copy button.

`GET /public/1/epg.xml` returns the planned schedule for channel 1 without
authentication when `playlist.public_epg` is enabled. Disabled channels, folder
mode and JSON playlists return 404. Saving folder mode or JSON storage clears
the opt-in. The default window begins on the current broadcast day and covers
three days.
Use `?from=2027-01-01&days=7` to choose a start date and a window from one to
seven broadcast days. Dates follow the channel's timezone and broadcast day
start. A shorter configured target length limits each daily guide. Infinite
playlists repeat until a replacement day or the end of the window. The stable
XMLTV channel ID is `ffplayout-1`.

Titles come from the playlist or media catalog. Untitled local clips use the
filename stem, and untitled remote clips use “Programme”. Catalog descriptions
are optional. Keep these fields suitable for public display. Titles and descriptions
that look like paths or URLs are skipped. Advertising is exported as
“Advertisement” for the scheduled duration. Live takeovers, manual navigation,
missing media, filler, runtime timing corrections and later edits can change
what actually airs.

Successful playlist writes invalidate cached feeds. Other catalog metadata
changes can take up to 30 seconds to appear. Clients can send `If-None-Match`
with the last returned ETag. Feeds above 2 MiB require a smaller window.
