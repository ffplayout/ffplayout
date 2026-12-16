# Pipeline implementation backlog

This backlog tracks work based on configuration storage introduced by migrations
4 and 5 (`00004_pipeline_options.sql` and
`00005_output_live_inputs_and_audio_processing.sql`). The migrations create safe
defaults. Completed work packages describe options already supported by the pipeline.

Each package is designed to be completed independently by a future agent. Do
not expose a field in the API or frontend before its engine path validates and
uses it.

## Shared rules

- Preserve the current defaults and behaviour when every new option is empty.
- Keep FFmpeg option dictionaries scoped to their layer: protocol, demuxer,
  encoder, muxer, or device. Do not pass one dictionary to another layer.
- Reject unknown, empty, incompatible, or security-sensitive options before
  saving configuration. Never silently ignore options left by FFmpeg.
- Keep enforced operational settings, such as network timeouts and HLS segment
  management, under ffplayout's control.
- Add database, API, engine, and UI tests as part of the same package.
- Migration 5 shipped in v2.10.0. Make further schema changes in new migrations.

## 1. Source protocol and demuxer options

**Stored fields:** `config_source.protocol_options`,
`config_source.demuxer_options`

Implement options used while opening playlist media sources. These options are
separate from `config_live_input`, which configures takeover sources.

- [x] Load and save per-channel defaults through the configuration API and
  expose them in General settings.
- [x] Accept optional `input_options` on playlist clips. Apply compatible
  channel defaults first and override individual keys on the clip.
- [x] Keep protocol options on network inputs and demuxer options on the
  selected input format. Preserve ffplayout's existing network timeouts.
- [x] Validate supported options against FFmpeg without contacting the source.
  Check consumption when opening an input.
- [x] Use the resolved options on playlist probing, playback and seek reopen.
  Include them when deciding whether a cached probe can be reused.
- [x] Add an editor for channel defaults and clip overrides with translations.

See [playlist source options](../docs/api.md#playlist-source-options).

## 2. RTMP/SRT live listeners and takeover

**Stored table:** `config_live_input`

RTMP and SRT `connection` listeners already use this table and run concurrently.
The engine selects the highest-priority ready listener (stable ID as
tie-breaker) without pre-empting an active takeover. Protocol and demuxer
options are separate; `format=live_flv` is an explicit RTMP demuxer override,
not a default. Only the RTMP/SRT connection-listener work belongs here.

- [x] Add configuration models, save/load API, validation, and a UI for
  prioritised RTMP/SRT listeners. The supported FFmpeg input protocol is
  checked when an enabled listener is saved.
- [x] Use `rtmp` and `srt` backend identifiers with listen URLs in
  `identifier`; support multiple concurrent listeners on distinct ports.
- [x] Validate protocol `options` and separate `demuxer_options` per backend;
  pass each map only to its corresponding FFmpeg input layer.
- [x] Implement `connection` takeover on the first decoded video frame.
- [x] Arbitrate ready listeners by descending `priority` (0–100) and stable
  `id`; an active takeover is not pre-empted automatically.
- [x] Migrate the former RTMP address and enabled state into its
  `rtmp`/`connection` entry; the legacy API fields are not retained.
- [x] Expose listener sessions, readiness, selection, and the active takeover
  through playout status events.
- [x] Show RTMP/SRT listener status and the latest error in the Player using
  playout SSE events. Opening and waiting for input share a state because
  FFmpeg's blocking open call combines them. Error codes omit source details.
- ~~Expose and enforce `max_duration_seconds` as a hard cutoff for RTMP/SRT connection listeners.~~
  Not planned: a fixed limit could interrupt a legitimate long broadcast.

**Acceptance criteria:** RTMP and SRT listeners can wait concurrently without
blocking one another; priority selects among ready listeners but never
pre-empts one already on air; ending the active input returns to the playlist
or selects a still-ready listener.

## 2a. NDI/DeckLink live-input foundation

**Stored table:** `config_live_input`; **depends on:** package 2.

NDI and DeckLink share the manual takeover controls for persistent sources. An
available signal puts the source on standby. The operator takes it on air from
the Player.

- [x] Store NDI source names and DeckLink hardware IDs in `config_live_input`.
- [x] Report build availability and expose discovery. Device capture uses a
  source identifier and bypasses network protocol and demuxer options.
- [x] Reuse manual selection and return-to-playlist controls. RTMP and SRT
  retain their configurable connection takeover policy.
- [x] Use the existing live idle timeout as the video signal-loss grace period.
  Publish readiness and capture failures through the existing listener status.
  A recovered source returns to standby under a new session.

**Acceptance criteria:** the operator takes a source on air and can return to
the playlist manually. A sustained signal loss returns to the current
scheduled position after the grace period. A recovered signal is available for
another manual takeover. Unsupported hardware or modes report a clear error.

## 3. Output protocol options

**Stored field:** `config_output.protocol_options`

Implement transport-level output settings separately from existing
`muxer_options`.

- [x] Define supported options per output transport: RTMP, SRT, UDP, and
  custom network outputs.
- [x] Merge validated user settings with enforced output timeout settings when
  the FFmpeg output context is opened.
- [x] Explicitly decide how secrets such as SRT passphrases are stored and
  redacted from logs and API responses before exposing them in the UI.
- [x] Reject irrelevant options for file, HLS, and desktop outputs.

SRT passphrases and other protocol values intentionally use the same storage
and authenticated configuration API representation as the existing advanced
option maps: they are stored and returned unchanged. Output URLs and option
dictionaries must not be written to logs. A future masked-secret API can be
added as a separate hardening measure without changing the FFmpeg pipeline.

**Acceptance criteria:** examples such as SRT latency and UDP packet size work;
unsupported or unsafe settings are rejected without affecting a running output.

## 3a. Output container metadata

**Stored field:** `config_output.metadata_options` (JSON map in a new
migration; do not add dedicated `service_name` or `service_provider` columns).

Output metadata belongs to the FFmpeg output context, not to its muxer or
protocol option dictionaries. MPEG-TS reads `service_name` and
`service_provider` from this metadata to populate the DVB service description.

- [x] Add a generic output metadata map to the database, API, engine config,
  and advanced UI with translations.
- [x] Validate metadata keys, values, and size before saving. Container-specific
  tag support remains the responsibility of the selected FFmpeg muxer.
- [x] Set output-context metadata before writing the muxer header. Do not pass
  metadata through `muxer_options` or `protocol_options`.
- [x] Verify the resulting MPEG-TS service metadata with a container-level
  regression test; preserve FFmpeg defaults when the map is empty.

**Acceptance criteria:** an SRT, UDP, or custom MPEG-TS stream can advertise a
configured DVB service name and provider; other formats can receive arbitrary
global tags where their muxer supports them. Invalid metadata is rejected and
empty configuration keeps FFmpeg defaults.

## 4. Audio encoder options

**Stored fields:** `config_output.audio_options`,
`config_recording.audio_options`

Add the audio counterpart to the existing validated video encoder options.

- [x] Extend output and re-encode recording configuration models and update
  paths.
- [x] Add FFmpeg-native encoder-option validation comparable to
  `video_options`; users enter option names explicitly in the advanced editor.
- [x] Apply options to the audio encoder context and fail if FFmpeg leaves an
  option unused.
- [x] Provide an advanced UI editor while leaving the option map empty by
  default so FFmpeg retains control of codec defaults.

**Acceptance criteria:** AAC/Opus or other supported codec options survive a
save/reload cycle, affect the encoder, and invalid values are rejected before
the output is restarted.

## 5. Program audio layout

**Stored field:** `config_audio.program_layout`

Stereo is the default program layout. The internal 5.1 layout uses FFmpeg's
native order FL, FR, FC, LFE, BL, BR. Stereo input occupies FL and FR on the
program bus, mono occupies FC, and side surrounds map to the corresponding
rear channels. For stereo-sourced samples, the 5.1 encoder adds a quarter of
the stereo sum to FC and a quarter of the respective stereo differences to
BL and BR. LFE stays silent. The stereo encoder keeps the original stereo
mix and uses FFmpeg's downmix for native surround.

- [x] Define supported layout names and validate them using FFmpeg channel
  layouts.
- [x] Replace fixed `ChannelLayout::STEREO` assumptions in decoding, resampling,
  mixing, silence generation, loudness analysis, encoding, and tests.
- [x] Decide and document deterministic upmix/downmix behaviour for mismatched
  source layouts.
- [x] Keep desktop output stereo until it has an explicit multichannel device
  implementation; reject unsupported layouts there rather than dropping
  channels silently.

**Acceptance criteria:** mono, stereo, and at least 5.1 program audio remain
sample-synchronised with video and pass through an encoded output without
channel loss or reordering.

## 6. Multiple output audio tracks

**Stored table:** `config_output_audio`

Implement independent output tracks after the program-audio bus supports the
necessary layouts.

Independent SRT outputs can select Stereo, 5.1, or both. Native MPEG-TS and
fMP4 HLS support Stereo or Stereo + 5.1. Stereo is the default rendition in
the HLS master. The presets persist their program tracks in the existing
track table. Tracks can override the output's codec, bitrate and encoder
options independently. HLS publishes track titles and language tags. SRT
signals track language with the MPEG-TS three-letter code.
Packet-copy recordings can select 5.1 on dual-track sources. Dedicated
recording encoders use stereo.

- [x] Presets use the program bus (`source = program`, `source_index = 0`).
- [x] Set track ordering and default selection through the presets. Stereo
  comes first in dual-track output.
- [x] Allow per-track title, language, codec, bitrate, and encoder options.
- [x] Create one encoder and muxed stream per preset track.
- [x] Support stream/HLS metadata and verify client-visible language/default
  metadata in generated playlists or containers.
- [x] Allow packet-copy recordings to select their audio track independently.
- [x] Allow a custom channel map per track. Each output speaker can select
  one program speaker. Unassigned speakers are silent when a map is set.
  An empty map uses the standard routing documented above.

**Acceptance criteria:** two differently configured tracks are encoded,
interleaved, labelled, and selectable by a consuming player; duplicate track
positions remain impossible at database and API level.

## 7. Device output foundation

**Stored fields:** `config_output.device_backend`,
`device_identifier`, `device_options`

Device outputs receive raw program frames, follow the program clock, and run in
independent output workers. Desktop stays a window-based output.

- [x] Add a `device` output mode with backend-specific validation and an output worker.
- [x] Gate device backends behind explicit Cargo features and report unavailable
  backends through output status.
- [x] Discover compatible DeckLink outputs and offer their hardware identifiers
  in the output editor.

### 7a. NDI output backend

- [x] Publish an NDI network source under a configured name using the NDI 6
  runtime and the `ndi-output` Cargo feature, enabled by default in ffplayout.
- [x] Send progressive UYVY video and stereo PCM with timecodes derived from
  program PTS. The sender advertises the configured name for receiver discovery.
- [x] Verify local reception alongside HLS with the opt-in
  `virtual_ndi_receives_program_audio_and_video` test.
- [ ] Qualify receiver playback on another host over a production network.

See [NDI output](../docs/output.md#ndi) for the runtime and build settings.
To check reception, run
`virtual-ndi probe --source "Your source name" --duration 15`.

## 8. DeckLink output backend

**Depends on:** packages 5 and 7.

- [x] Keep NDI and DeckLink in `ff-devices` while the engine owns the output
  worker. Use the Blackmagic Desktop Video SDK through a C++ bridge behind
  `decklink-output`, with SDK headers on macOS and Linux and MIDL on Windows.
  Load the driver at runtime.
- [x] Discover supported progressive 1080p UYVY modes through 60 fps. Schedule video and
  48 kHz stereo PCM on the same timeline and reject unsupported settings.
- [x] Add an opt-in playback and reopen test for virtual or physical devices.
- [ ] Qualify the physical SDI output with a BNC loopback, including A/V sync
  over a long run and recovery after signal or device loss.
- [ ] Extend mode selection to 10-bit video and other frame rates. Add a
  rational program clock for fractional rates, embedded multichannel audio,
  and audio-pair mapping.

See [DeckLink SDI](../docs/output.md#decklink-sdi) for setup and the emulator test.

## 9. NDI live-input backend

**Depends on:** packages 2 and 2a.

- [x] Receive through the NDI SDK using the existing NDI build feature.
- [x] Discover and select sources by full NDI source name.
- [x] Connect NDI reception and signal loss to the manual takeover controls.
- [x] Add an opt-in capture test that consumes a named local NDI sender.

**Acceptance criteria:** a disconnected NDI sender can reconnect on standby
without a process restart. The operator can take it on air again.

## 10. DeckLink live-input backend

**Depends on:** packages 2, 2a, and 5.

- [x] Use the direct DeckLink SDK bridge and existing runtime loader.
- [x] Discover input devices and capture progressive 1080 SDI at the program
  frame rate, with the first embedded stereo pair at 48 kHz.
- [x] Connect signal-loss recovery to the shared manual takeover controls.
- [x] Add an opt-in capture test for a named real or virtual DeckLink input.
- [ ] Verify signal loss and format changes on physical SDI hardware.
- [ ] Consider selectable input modes and a multichannel embedded audio map.

**Acceptance criteria:** an SDI source can be taken on air and returned to the
playlist predictably; signal loss cannot cause rapid takeover flapping.

## 11. End-to-end hardware frame pipeline

**Depends on:** packages 5, 7, and the chosen decoder/filter backend.

The current path uses CPU decoding/compositing and uploads only immediately
before a hardware encoder. Treat a full hardware path as a separate project.

- [ ] Introduce a hardware-device and frame-context manager shared by decoder,
  processing, encoder, and device output.
- [ ] Define supported paths explicitly, for example VAAPI decode → processing
  → VAAPI encode, rather than claiming generic zero-copy support.
- [ ] Keep CPU fallback and deterministic format conversion for every hardware
  boundary.
- [ ] Benchmark transfer points and add capability reporting to the API/UI.

**Acceptance criteria:** each advertised path is feature-gated, observable in
logs/capabilities, has a CPU fallback, and is tested without regressing the
existing CPU pipeline.

## 12. Copy mode (stream copy without re-encoding)

Stream copy supports playlist and folder sources with native HLS and muxed stream outputs.
It selects one audio track per channel. Mixed-codec fMP4 is opt-in with muxed
audio and needs target-player interoperability testing. Multiple copied audio
tracks and external clip audio are outside the current implementation.

**Depends on:** packages 3, 3a, and 6 for output protocol, container, and
track handling.

Allow a channel to remux media packets directly from source to output without
decoding or encoding (the equivalent of `-c copy`). Copy mode is a distinct
pipeline, not a variant of the encoding pipeline.

**Hard constraints:** no frame is decoded or encoded in copy mode. Only
packet-level processing is allowed: demuxing, codec parsers (to find frame
boundaries, durations, and keyframes), bitstream filters needed to repackage
the stream for the target container, and muxing. These do not touch pixel or
sample data. No decoder, filter graph, scaler, resampler, or encoder runs. This
excludes all filters (scale, fps, format, deinterlace, loudness, fades, text),
graphics overlays, program audio layout changes, and burned-in subtitles or
timecode. Any option that needs decoded frames must be rejected, not silently
ignored.

Repackaging examples that stay packet-level: MP4/MKV to MPEG-TS or HLS
(`h264_mp4toannexb`, `hevc_mp4toannexb`), AAC to ADTS or back
(`aac_adtstoasc`), FLV/RTMP extradata handling (`extract_extradata`), and
timestamp rescaling. Compatible pre-encoded filler packets may be muxed on the
same program clock. An operation that requires transcoding, such as codec,
sample-rate, or frame-rate conversion, must produce an explicit error. Video
cuts follow the keyframe and packet boundaries described below.

- [x] Add a per-channel opt-in (new migration, default off) that selects the
  copy pipeline. Preserve existing behaviour when disabled.
- [x] Reject incompatible copy configurations at save time and startup.
  Disallow encoder and audio processing options, recording, graphics, live
  takeover, and raw device outputs. Validate native HLS playlist names and
  shared-audio name collisions, and check custom muxer availability.
- [x] Restrict incompatible channel and output controls in the UI. Keep
  existing incompatible settings reachable so they can be cleared before
  saving the switch to copy mode.
- [x] Allow one video variant per HLS output in basic copy mode. Validate
  configured variants at save time and startup when source variant copy and
  transcode fallback are both enabled.
- [x] Open the source with the resolved protocol/demuxer options (package 1),
  create output streams from the input stream parameters, and forward
  packets with timestamps rescaled between time bases.
- [x] Check known muxer and codec incompatibilities before opening the stream
  destination. When a muxer has no codec query, use its header writer as the
  compatibility check before sending media packets. Native HLS validates the
  codec and segment container combination. Packet parsers and muxer
  repackaging preserve compressed payloads where the container permits.
- [x] Keep a continuous program timeline across clips and check DTS in the
  output time base. Check track configuration at clip transitions and fail
  incompatible destinations while healthy destinations continue.
- [x] Interrupt blocking copy inputs on Next, Back, and Reset. Run the
  configured clip-start tasks through the same dispatcher as normal playout.
- [x] In native HLS, continue writing the same media playlist when switching
  between supported track configurations, including changes in resolution,
  frame rate, audio layout, or codec. Use the same packet-level transition
  for audio and video. Close the current segment and
  mark the first segment with the new configuration using
  `EXT-X-DISCONTINUITY`. Start video at an independently decodable keyframe,
  preserve the program clock and media sequence, and align the transition in
  separate audio and video playlists. Publish a new init segment with
  `EXT-X-MAP` when the fMP4 track configuration changes and retain old init
  segments while referenced. In MPEG-TS, emit the updated program tables and
  codec configuration needed to decode the new segment.
- [x] Provide an explicit codec-family switch opt-in for native fMP4 with
  muxed audio. Keep the segment container and track topology fixed.
- [x] Assemble the master playlist `CODECS` declaration from the codec
  configurations still present in the published window. Omit the declaration
  if any retained media has unknown codec metadata.
- [x] Verify codec-family switches on the documented target players, including
  uninterrupted playback and joining before and after the switch. See
  [RFC 8216](https://datatracker.ietf.org/doc/html/rfc8216#section-6.2.4)
  and [Apple's HLS authoring specification](https://developer.apple.com/streaming/hls-authoring-specification-for-apple-devices.html).
  Firefox with HLS.js and native Safari played through H.264/HEVC and
  AAC/Opus and joined on both sides without reported buffering in the local
  tests. Brave played both with buffering events. FFmpeg playback failed
  at the transitions, even though the fragments decoded independently.
- [x] Seeking, in-points, and out-points: start only at keyframes (video
  cannot be cut frame-accurate without re-encoding). Document the
  deviation and either snap to the previous keyframe or reject the clip.
  Cut at the end on packet boundaries; end video at a GOP boundary where
  possible.
- [x] Probe the selected tracks for missing codec parameters and measure
  their coverage from packet timestamps and durations. Rebase audio and
  video together. Use bounded lookahead and interleave audio silence or
  video filler while the other track is still running.
- [x] Trim audio that extends past the clip boundary on packet boundaries.
  Fill a short or missing audio track with compatible pre-encoded silence.
  Keep gap detection, scheduling, and timestamp assignment codec-agnostic.
  Select filler by matching the probed track configuration, including sample
  rate, channel layout or mapping, and codec configuration. Keep
  codec-specific compatibility and packet duration or delay handling separate
  from the scheduling logic. Support AAC and Opus as the initial silence
  formats where the target muxer and container support them. For a missing
  track, use the established output track configuration derived from a
  compatible source. If no compatible configuration or silence is available,
  report a clear error. Use actual packet timing on the program clock so rounding
  and padding do not accumulate across clips.
- [x] When video ends early, use a compatible pre-encoded video filler, such
  as black, starting at an independently decodable keyframe. Match it to the
  probed video configuration and end it at the scheduled clip boundary within
  the video packet and keyframe constraints. Report a clear error when no
  compatible filler is available.
- [x] Pace output in real time using packet timestamps for live outputs
  (stream, HLS); no pacing is needed for file output. Keep network timeouts
  and HLS segment management under ffplayout's control. HLS segments can
  only split on keyframes, so segment duration follows the source GOP.
- [x] Use a configured pre-encoded filler for an unavailable source. Report
  playback errors when the slot cannot be filled. At a broadcast-day boundary,
  wait for the scheduled start if no compatible filler is available. Live
  takeover is unsupported in copy mode.
- [x] Select the first video track and one configurable audio track by ordinal.
  Drop unselected tracks, including data and subtitles.
- [x] Expose the running copy mode and selected tracks through the output
  status API and UI. Log track selection and use the destination error
  status for rejected clips or incompatible outputs.
- [x] Regression coverage includes TS/fMP4 remuxing, preserved video packet
  payloads, selected audio, HLS configuration changes with separate audio,
  AAC-LC and Opus padding, MPEG-TS audio with no duration metadata, and HLS
  segment publication while video filler covers a longer audio tail. Also
  cover navigation interruption, multiple local outputs, and basic copy
  configuration rejection.
- [x] Cover missing and overlong audio, incompatible filler, repeated A/V
  cuts, and independent decoding of TS segments after track changes. Verify
  independent fMP4 fragment decoding after switching H.264 to HEVC or AAC
  to Opus and returning to the original codec.

### Optional extensions

- [x] Add an opt-in transcode fallback for one native HLS output. Derive
  codec families, dimensions, frame rate and sample rate from the first clip.
  Support H.264, HEVC and AV1 with mono or stereo AAC or Opus where the output
  container and installed encoders support them. Encode incompatible local
  clips through the existing encoders and publish through the same HLS worker
  and program clock.
- [x] Preserve up to eight variants from a local or finite HTTP(S) fMP4 or MPEG-TS master source
  with muxed audio or up to eight renditions in one audio group. Recover missing transport
  parameters from compressed packets. Preserve variant order, bandwidth,
  resolution, and the shared track title and language. Use aligned segment
  cuts and discontinuities on clip changes. Reject incompatible ladders.
- [x] Combine source ladder copy with a fixed HLS output configuration.
  Start from a regular clip or HLS master. Decode one video/audio pair for
  transcoding to the configured variants, then resume packet copy on compatible
  masters. Encode shared audio once.
- [x] Use the configured source audio track for native HLS transcode fallback,
  including with a fixed output ladder.
- [x] Add an opt-in fallback for a single RTMP, SRT or UDP output. Reopen
  the muxer on changes, keep the program clock and interleave audio and video
  as they are encoded. Loopback tests cover UDP, RTMP and SRT, with
  independent receiving sessions for connection-oriented transports.
- [x] Allow per-rendition frame rates, audio sample rates and audio layouts
  in the configured copy ladder. Require a common keyframe grid. Verify
  25/15/20 fps, 48/44.1/32 kHz and stereo/mono/5.1 in fMP4 and MPEG-TS.
- [x] Select an alternate audio rendition from the first source variant's
  audio group when transcoding to a fixed ladder.
- [x] Preserve multiple alternate audio renditions in source-ladder packet
  copy. Use one common source group and retain labels and default selection.
- [x] Configure additional audio tracks for a fixed copy ladder with shared audio.
  Transcode the selected tracks on the program clock, fill missing tracks
  with silence and resume packet copy when the full source group matches.
- [x] Verify full-ladder playback and switching across target players. Brave
  and Firefox with HLS.js and native Safari played both renditions of the fixed fMP4 and MPEG-TS
  ladders and switched quality without buffering in the local tests. Automated
  tests also decode each fixed rendition through its entire retained window.

**Acceptance criteria:** retained source packets are copied with only the
repackaging required by the output container. Compatible pre-encoded filler
keeps the program on schedule without decoding or encoding during playout.
Copy mode rejects filters and overlays. Configured HLS variants require both source variant copy and transcode fallback.
It reports incompatible clips unless a configured fallback can handle them.
The default encoding pipeline preserves its existing behavior.
