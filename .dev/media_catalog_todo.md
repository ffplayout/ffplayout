# Media catalog and program planning

Prepare the catalog for scheduling before adding database-backed playlists.
Work through sections 1–3 first. Sections 4–5 cover scheduling and the editor.
Section 6 is optional follow-up work. See the [development notes](README.md)
and the [current API](../docs/api.md).

## 1. Keep media references stable

- [ ] Update catalog paths when the file browser moves or renames a file or
  folder. Preserve media IDs, attributes and working preview links.
- [ ] On import, look up the channel, folder and filename first. For an unknown
  path, use the sampled file hash and size to find possible moves within the
  channel. Add an index on `(file_hash, size_bytes)`.
- [ ] Relink automatically only when one missing original matches one new file.
  Keep both entries if both files exist. Leave ambiguous matches for review.
  A sampled hash alone cannot prove that two files are identical.
- [ ] Add `missing_since` to `media_files`. Mark missing media used by a
  playlist, including external audio, and reactivate it when it returns.
  Show affected playlists before manual removal. Never cascade a catalog
  deletion into the schedule.
- [ ] Keep automatic removal of unreferenced missing files after a successful
  scan. Limit cleanup to the scanned scope. Skip cleanup on cancellation,
  incomplete scans, inaccessible storage or suspected mount loss. Define how
  to distinguish an empty folder from an unavailable mount.
- [ ] When content changes at an existing path, refresh technical metadata
  and flag affected scheduled clips for validation. Preserve planned timing.

**Verify** file and folder renames, moves between folders, duplicate copies,
ambiguous matches, temporary storage loss, reappearance and channel isolation.
Repeat the deletion tests with scheduled video and audio once section 4 lands.

## 2. Preserve editorial changes and complete media editing

- [ ] Distinguish imported values from manual edits, including explicitly
  cleared fields and speaker assignments. A normal reimport should refresh
  technical data and automatically managed fields while preserving edits.
- [ ] Offer separate actions to reapply filename rules and regenerate previews.
  Show which manual values would be replaced before overwriting them.
  Keep the existing random thumbnail action independent of metadata updates.
- [ ] Edit typed attributes on the media detail page. Validate values on the
  server using the same rules as the importer.
- [ ] Search, assign and remove reusable entries such as speakers and series.
  Support multiple assignments and creating entries from the media editor.
- [ ] Create, edit, sort and delete entries independently of files. Show usage
  counts and distinguish removing an assignment from deleting a shared entry.
  Respect channel access and permissions for global definitions and entries.
- [ ] Save file details, attribute values and assignments in one transaction.

**Verify** a manual title and two assigned speakers survive normal reimport
and preview regeneration. An invalid attribute must leave the entire edit
unchanged. Editing a shared speaker should update all linked media.

## 3. Make the catalog useful for planning

- [ ] Add `modified_at` for filesystem modification time, `updated_at` for
  catalog changes and a filterable `validation_status` to `media_files`.
  Keep `created_at` and the detailed validation issues in `metadata`.
- [ ] Use unchanged size and modification time to avoid redundant hashing on
  normal scans. Still process changed rules, missing previews and incomplete
  validation. Provide a forced rescan for changes that preserve both values.
- [ ] Combine text search with attribute, duration, availability and validation
  filters. Apply filters before pagination and return matching totals.
- [ ] Test a query for a series, a speaker and valid, available episodes
  between 25 and 35 minutes. Check query cost on a large catalog.
- [ ] Add duplicate review and bulk attribute editing after single-file
  editing works reliably.

## 4. Store and edit playlists in the database

Proposed schema, to be checked against the existing `JsonPlaylist` and
`Media` models before implementation.

| Table | Proposed columns |
| --- | --- |
| `playlists` | `id`, `channel_id`, `date`, `revision`, `created_at`, `updated_at` |
| `playlist_items` | `id`, `playlist_id`, `position`, `media_file_id`, `source`, `audio_file_id`, `audio`, `title`, `in_ms`, `out_ms`, `duration_ms`, `ad`, `graphics`, `input_options` |

- [ ] Use one playlist per channel and broadcast date. Give each occurrence
  its own stable ID so the same file can appear repeatedly with different
  trims, titles, graphics and input options.
- [ ] Resolve optional video and audio references within the playlist's
  channel. Keep direct sources for uncataloged files, URLs and live inputs.
  Define unambiguous source precedence and preserve existing fallback behavior
  for missing files.
- [ ] Store the planned source duration and trim points independently of
  later imports. Derive start times from playlist order and playable lengths.
  Warn if a replacement file is shorter than its scheduled out point.
- [ ] Save a playlist and its ordered items atomically. Check the revision
  on update and delete. Reject stale edits without losing the editor draft.
- [ ] Allow the channel to select JSON or database storage. Keep JSON import
  and export, including external audio, graphics, advertising and clip input
  options. Export playable paths so files remain portable outside this database.
- [ ] Route playlist reads, writes, generation, deletion and change detection
  through the selected storage backend. Preserve existing API permissions.
  Define backup and restore behavior for playlist and catalog IDs together.
- [ ] Resolve a complete playlist at load or reload and reuse the existing
  player model. Keep database access out of frame and packet processing.

**Verify** JSON round trips, concurrent editors, rollback after a failed save,
active playlist changes, day rollover, daylight-saving transitions, infinite
playlists, navigation, live takeover and stream-copy restrictions. Compare the
same schedule through both backends, including accumulated timing after many
trimmed clips.

## 5. Integrate the catalog into the playlist editor

- [ ] Offer the catalog alongside the file browser. Reuse its filters,
  pagination, thumbnails and validation indicators.
- [ ] Support drag-and-drop and multi-selection. Preserve media references
  when duplicating, moving, splitting or copying playlist items.
- [ ] Show missing media and invalid trims in the schedule. Allow replacing
  a reference while retaining clip settings and checking the new duration.
- [ ] Show where and when a medium is scheduled from its detail page.

## 6. Later extensions

- [ ] Consider optional automatic imports for filesystem changes.
- [ ] Record actual airings separately from planned items. Account for
  skipped clips, partial playback, live interruptions and restarts.
- [ ] Use airing history for last-played filters and minimum repeat intervals
  during playlist generation.
- [ ] Reuse planned times and editorial metadata for the [XMLTV EPG](epg_todo.md).
