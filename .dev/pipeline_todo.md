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

**Depends on:** packages 3, 3a, and 6 for output protocol, container, and
track handling.

Allow a channel to remux media packets directly from source to output without
decoding or encoding (the equivalent of `-c copy`). Copy mode is a distinct
pipeline, not a variant of the encoding pipeline.

**Hard constraints:** no frame is decoded or encoded for clips that are
copied (the only exception is the opt-in transcode fallback for incompatible
clips below). Only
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
timestamp rescaling. Anything that cannot be done this way (different codec
required, silence for a missing audio track, sample-rate or frame-rate
conversion, frame-accurate cuts) is not possible while copying and must be an
explicit error, unless the transcode fallback is enabled for the channel.

- [ ] Add a per-channel opt-in (new migration, default off) that selects the
  copy pipeline. Preserve existing behaviour when disabled.
- [ ] Validate at save time: reject combinations with filters, graphics
  overlays, encoder options, audio encoder options, audio layout/track
  mapping that requires processing, live-input takeover that needs
  re-encoding, and NDI/DeckLink outputs (raw frames only). Disable these
  controls in the UI while copy mode is active.
- [ ] Open the source with the resolved protocol/demuxer options (package 1),
  create output streams from the input stream parameters, and forward
  packets with timestamps rescaled between time bases.
- [ ] Check codec/container compatibility before starting: the source codecs
  must be allowed in the output muxer (e.g. MPEG-TS, HLS, FLV/RTMP, SRT).
  Fail with a clear error instead of a broken stream. Fix up codec tags and
  bitstream filters needed for remuxing (e.g. `h264_mp4toannexb`,
  `aac_adtstoasc`) as part of the muxer, not as user filters. Use parsers
  only to recover missing timing/keyframe information, never to decode.
- [ ] Handle the playlist: ensure continuity across clips with continuous
  timestamp offset and monotonic DTS. Clips with differing codec,
  resolution, frame rate, sample rate, or channel layout cannot be joined
  seamlessly; probe each clip and compare it with the output profile
  (see transcode fallback). Document that the output codec parameters must
  match across all clips that are copied.
- [ ] Transcode fallback for incompatible clips (per-channel opt-in, default
  off): a clip whose codec, resolution, frame rate, sample rate, channel
  layout, or container requirements do not match the copy output profile is
  decoded and encoded to that profile, so the output stays seamless. Use the
  regular encoding pipeline for this clip, but without filters beyond what is
  needed for the conversion and without graphics overlays. Compatible clips
  keep being copied. Start the transcoded clip at a keyframe boundary of the
  output stream (force an IDR), match the output GOP/timestamps, and log
  per clip whether it was copied or transcoded and why. With the fallback
  off, an incompatible clip is skipped with a warning or stops with an error
  (configurable). Define the output profile from the first clip or an
  explicit channel setting; encoder settings come from the channel's
  existing encoder options.
- [ ] HLS variant sources: if a source is a `master.m3u8` with variants,
  keep the variants in the output as HLS variants instead of selecting one.
  Parse the master playlist, copy each variant's video/audio packets to its
  own variant output and write a matching master playlist (bandwidth,
  resolution, codecs, audio/subtitle groups). Keep variant names, order, and
  alternate audio renditions. Require every playlist clip to offer the same
  variant ladder; otherwise apply the transcode fallback or reject the clip.
  Keep segment boundaries aligned across variants (keyframe-aligned),
  per-variant timestamp continuity, and discontinuity handling at clip
  changes. Only available with an HLS output; reject it for other outputs
  at save time. A non-master source (single media playlist) uses the normal
  single-stream path.
- [ ] Seeking, in-points, and out-points: start only at keyframes (video
  cannot be cut frame-accurate without re-encoding). Document the
  deviation and either snap to the previous keyframe or reject the clip.
  Cut at the end on packet boundaries; end video at a GOP boundary where
  possible.
- [ ] Pace output in real time using packet timestamps for live outputs
  (stream, HLS); no pacing is needed for file output. Keep network timeouts
  and HLS segment management under ffplayout's control. HLS segments can
  only split on keyframes, so segment duration follows the source GOP.
- [ ] Define behaviour for filler, missing-file, and live-input fallbacks:
  fillers must also match the codec parameters, otherwise use the transcode
  fallback or report an error.
- [ ] Select streams explicitly (first video, selected audio tracks);
  drop data/subtitle streams unless the output container supports them.
- [ ] Expose status, logs, and capabilities to the API/UI showing that copy
  mode is active, which streams are copied, and why a clip was rejected.
- [ ] Tests: remux of H.264/AAC into MPEG-TS and HLS, timestamp continuity
  across two matching clips, rejection or transcode of mismatched clips, `master.m3u8` source with
  multiple variants producing matching HLS variants and master playlist,
  rejection of
  filters/graphics/encoder options in validation, and verification that
  packets are bit-identical to the source.

**Acceptance criteria:** with copy mode enabled, video and audio packets
reach the output unchanged without any CPU decode/encode work; no filter or
overlay can be configured; incompatible clips are transcoded (if enabled) or produce explicit
errors; `master.m3u8` variants are preserved in HLS output; and the default encoding pipeline is unaffected.
