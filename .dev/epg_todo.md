# XMLTV EPG export

- [x] Opt in per channel through `playlist.public_epg` in the playout settings.
      Apply changes on save without restarting playout or the service.
      Export only database playlists through `/public/{id}/epg.xml`.
- [x] Use stable IDs (`ffplayout-<channel id>`) and a window of one to seven
      broadcast days. The default is three days beginning today.
- [x] Use playlist titles, catalog names, or a filename-stem fallback. Use
      a neutral title for untitled remote media and omit source URLs and paths.
- [x] Export catalog descriptions when present. Existing playlists require
      no new description field. Export ad slots as “Advertisement”.
- [x] Derive boundaries from trims, the channel timezone and day start.
      Preserve shared boundaries at XMLTV second precision. Repeat DB schedules
      in infinite mode from the same programme phase and stop at replacement days.
- [x] Bound the in-memory cache to eight feeds, 2 MiB per feed and 30 seconds.
      Invalidate after database playlist writes. Key by the schedule window and
      relevant channel settings. Return ETags for conditional requests.
- [x] Verify access policy, range limits, escaped XML, trims, DST, loop phase,
      empty days, file-JSON exclusion, cache reuse, expiry and invalidation.
      Validate the API response against the official XMLTV DTD with
      `FFPLAYOUT_TEST_XMLTV_DTD` set to the local DTD path.
- [x] Document the difference between planned and actual playout, and the feed
      configuration in [the API docs](../docs/api.md#xmltv-programme-guide).

External metadata providers, genres and artwork are outside this export.
