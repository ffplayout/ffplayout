# Media catalog and program planning

Prepare the catalog for scheduling before adding database-backed playlists.
Sections 1–3 cover the catalog. Sections 4–5 cover stored playlists and the
editor. Section 6 covers weekly planning and program continuation. Section 7
collects later extensions. See the [development notes](README.md)
and the [current API](../docs/api.md).

## 1. Keep media references stable

- [x] Update catalog paths when the file browser moves or renames a file or
  folder. Preserve media IDs, attributes and working preview links.
- [x] On import, look up the channel, folder and filename first. For an unknown
  path, use the sampled file hash and size to find possible moves within the
  channel. Add an index on `(file_hash, size_bytes)`.
- [x] Relink automatically only when one missing original matches one new file.
  Keep both entries if both files exist. Leave ambiguous matches for review.
  Limit relinking to complete folder scans. JSON playlists are path-based
  and independent of the catalog. Never crawl or rewrite them on import.
  A sampled hash alone cannot prove that two files are identical.
- [x] Add `missing_since` to `media_files`. Mark missing media used by a
  database playlist, including external audio, or by airing history. Hide it
  from normal searches and scheduling. Report the first absence only.
  Show affected playlists before manual removal. Never cascade a catalog
  deletion into the schedule.
- [x] Keep automatic removal of unreferenced missing files after a successful
  scan. Limit cleanup to the scanned scope. Skip cleanup on cancellation,
  incomplete scans, inaccessible storage or suspected mount loss. An empty
  storage root is ambiguous and leaves catalog records intact. On Unix,
  compare the recorded parent device and inode when the directory still exists.
- [x] After seven days, archive still-missing referenced files on the next
  successful scan. Transfer playlist and airing references atomically,
  preserve planned timing and remove unused previews. Offer separate missing
  and archive filters. Restore a unique original by channel, path, size and
  fingerprint, including manual edits. Keep replacements at the same path
  separate from the archived program.
- [x] When content changes at an existing path, refresh technical metadata
  and show the affected playlist names for trim validation. Preserve planned timing.

**Verify** file and folder renames, moves between folders, duplicate copies,
ambiguous matches, temporary storage loss, reappearance and channel isolation.
Include scheduled video, external audio and past airings in deletion tests.

## 2. Preserve editorial changes and complete media editing

- [x] Distinguish imported values from manual edits, including explicitly
  cleared fields and speaker assignments. A normal reimport should refresh
  technical data and automatically managed fields while preserving edits.
  Titles and descriptions, including descriptions explicitly cleared in the
  editor, already survive reimport.
- [x] Offer separate actions to reapply filename rules and regenerate previews.
  Show which manual values would be replaced before overwriting them.
  Keep the existing random thumbnail action independent of metadata updates.
- [x] Edit typed attributes on the media detail page. Validate values on the
  server using the same rules as the importer.
- [x] Search, assign and remove reusable entries such as speakers.
  Support multiple assignments. Global administrators can also create entries
  from the media editor.
- [x] Create, edit, sort and delete entries independently of files. Show usage
  counts and distinguish removing an assignment from deleting a shared entry.
  Respect channel access and permissions for global definitions and entries.
- [x] Save file details, attribute values and assignments in one transaction.

**Verify** a manual title and two assigned speakers survive normal reimport
and preview regeneration. An invalid attribute must leave the entire edit
unchanged. Editing a shared speaker should update all linked media.

## 3. Make the catalog useful for planning

- [x] Add a dedicated `media_series` table with a stable ID, channel, name
  and optional description. Give catalog files an optional series reference
  and optional season and episode numbers. Use the series ID for catalog
  filters. Allow editors to manage series independently of their files.
- [x] Extend the existing filename rules with targets for series, season and
  episode. For example, a rule can extract the series name and episode number
  from `Outdoor Stories # 03 # Alpine Trails.mp4`. Reuse or create a series
  within the channel using a normalized name, and save the link with the file
  in the same transaction. Keep manual assignments on normal reimport. Offer
  an explicit mapping for existing series attributes when moving them to
  `media_series`, and report ambiguous matches for review.
- [x] Deleting a series leaves its media files and JSON playlists intact.
- [x] Add channel-scoped media categories with a name and display color. Media
  can independently reference a category and a series, and can store season
  and episode numbers.
- [x] Add `modified_at` for filesystem modification time, `updated_at` for
  catalog changes and a filterable `validation_status` to `media_files`.
  Keep `created_at` and the detailed validation issues in `metadata`.
- [x] Use unchanged size and modification time to avoid redundant hashing on
  normal scans. Still process changed rules, missing previews and incomplete
  validation. Provide a forced rescan for changes that preserve both values.
- [x] Combine text search with attribute, duration, availability and validation
  filters. Apply filters before pagination and return matching totals.
- [x] Test a query for a series, a speaker and valid, available episodes
  between 25 and 35 minutes. Check query cost on a large catalog.
- [x] Add duplicate review and bulk attribute editing after single-file
  editing works reliably.

## 4. Store and edit playlists in the database

| Table | Stored data |
| --- | --- |
| `playlists` | Channel, broadcast date, revision, creation and update timestamps |
| `playlist_blocks` | Named groups and their stable IDs |
| `media_archive` | Historical media metadata and original location for missing video, external audio and airing references |
| `playlist_items` | Stable occurrence ID, playlist position, optional block and catalog references, and the existing clip settings including source, external audio, exact trims, graphics and source options |

- [x] Use one playlist per channel and broadcast date. Give each occurrence
  its own stable ID so a file can appear repeatedly with different settings.
- [x] Store optional named groups. Validate ownership and contiguity when
  saving, with playlist position as the single source of ordering.
- [x] Resolve video and audio catalog IDs within the playlist's channel.
  Prefer the current catalog path for linked items. Keep direct sources for
  uncataloged files, URLs and live inputs.
- [x] Store planned duration and trims independently of later imports and
  derive start times from playlist order. Flag missing media and out points
  that exceed the current catalog duration.
- [x] Save the playlist, blocks and clips atomically. Check the revision on
  update and delete. Leave the editor draft in place on conflict.
- [x] Allow the channel to select JSON or database storage. Import JSON as
  ungrouped clips. Export JSON in playback order with playable paths and
  clip settings. The portable export omits database IDs and block membership.
- [x] Match imported video and external audio paths to the channel's catalog.
  Reuse matching clip sequences and preserve deliberate repeats, blocks
  and existing item IDs. Keep the revision unchanged on a no-op import.
- [x] Read, save, generate and delete through the configured backend. Check
  database revisions at clip boundaries and look up the active day in
  infinite mode. Export and restore database playlists with the catalog.
- [x] Run a clock-controlled database day rollover and live-resume regression.
  Check fixed starts in both daylight-saving transitions.
- [x] Run a real RTMP live takeover into HLS while revising the database
  playlist. Verify return to the revised scheduled clip and record the interruption.
- [ ] Exercise day rollover, daylight-saving transitions and stream-copy
  timing with long-running output and real clocks.

**Verify** JSON round trips, concurrent editors, rollback after a failed save,
active playlist changes, day rollover, daylight-saving transitions, infinite
playlists, navigation, live takeover and stream-copy restrictions. Compare the
same schedule through both backends, including accumulated timing after many
trimmed clips. Verify that mixed grouped and ungrouped clips keep their playback
order after saving, loading and JSON export.

## 5. Schedule workspace

- [x] Give program planning a dedicated Schedule page. Follow the layout of
  daswort-manager-next using ffplayout's own controls and visual design.
- [x] Put the searchable media catalog on the left and the editable schedule
  on the right. Keep the Player page focused on playback and its playlist.
- [x] Open a read-only reference schedule for another date. Allow copying clips
  from it into the current draft or copying the program to another date.
- [x] Preview a continuation before appending it to the draft. Preserve the
  planned clips and offer the existing date and channel scopes.
- [x] Add catalog files by drag-and-drop or multi-selection. The scheduler
  works with both playlist backends.
- [x] Preserve catalog references when duplicating, moving, splitting or
  copying database playlist items.
- [x] Group consecutive clips, rename and ungroup blocks, and select whole
  blocks for moving or copying. Copies receive new block and occurrence IDs.
- [x] Expand and collapse blocks in the schedule without losing selection or
  changing clip order.
- [x] Show missing catalog media and invalid trims in database playlists.
- [x] Allow replacing a catalog reference while retaining clip settings and
  checking the new duration.
- [x] Show database playlist occurrences and offsets from the broadcast start
  on the media detail page, with links to the corresponding schedule days.

## 6. Weekly templates, fixed starts and program continuation

- [x] Add reusable weekly templates per channel for recurring time slots. Use the
  existing playlist generator's start time, duration, sources and shuffle
  settings as a starting point. Let a slot select a series, a set of media
  sources or a catalog filter. Templates generate dated playlists for review.
  Program blocks group concrete clips within those playlists. Template edits
  apply to future generation and leave existing schedules intact.
- [x] Use the catalog series ID in template slots and episode selection. Show
  affected slots before deleting a series and flag slots that need a replacement
  rule. Keep media and already scheduled clips intact.
- [x] Support fixed starts in the channel's time zone alongside flexible slots.
  Interpret early-morning starts relative to the broadcast day. Add a filler
  interval before a fixed start where needed. Report overlapping or short
  slots and reject nonexistent and ambiguous local start times.
- [x] Record database playlist attempts separately from the plan.
  Preserve completed, partial, skipped, fallback and live-interrupted
  outcomes. Mark unfinished attempts at the next run. Do not treat partial
  attempts as completed airings.
- [x] Use episode order, the current draft, completed airings and upcoming
  planned days when previewing continuation. Apply a configurable repeat
  interval. Leave the schedule unchanged until the operator adds the proposal
  and saves it.
- [ ] Measure actual aired duration where an interruption requires
  finer-grained reporting.

**Verify** series reuse on import, episode ordering, recurring slots across
broadcast days, gaps and overruns at fixed starts, continuation after skipped
or partial airings, and repeated generation without duplicate episodes or
overwritten edits.

Use the manager-api as a reference for grouping clips, series import and
continuation. Keep its separate normal and filler block types, five-minute
offsets, series trailer rules and weekday-based deferrals out of scope unless
a general use case emerges.

## 7. Later extensions

- [x] Reuse planned times and editorial metadata for the [XMLTV EPG](epg_todo.md).
