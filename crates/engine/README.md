# ff-engine

FFmpeg-based real-time media engine. It provides probing, file playback, live
listeners, audio/video normalization, graphics integration, encoding, recording
and parallel outputs. Application HTTP routes, database operations and playlist
file management belong to [ffplayout](../app/README.md).

`Playout` and `OutputConfig` are the main playback entry points. Playback and live
controls, output status, graphics controls and media-probing APIs are exported
from `src/lib.rs`.

The main source areas are:

- `input/`: demuxing, decoding and live reception.
- `playout/`: playback timing, transitions and fallback generation.
- `audio_mixer/` and `analysis/`: FFmpeg adapters and integration of
  [ff-audio](../audio/README.md).
- `graphics/`: program, clip and manual graphics adapters for
  [ff-graphics](../graphics/README.md).
- `output/`: encoders, output sharing, desktop display, recording, device
  adapters and the MPEG-TS and fMP4 writers used by [ff-hls](../hls/README.md).
- `loudness_preview/`: desktop loudness preview and device playback.
- `utils/`: engine configuration, FFmpeg capabilities and media helpers.

The program uses a rational video time base shared by all regular outputs.
Create integer-rate configurations with `OutputConfig::new` and rational-rate
configurations with `OutputConfig::with_frame_rate`. Audio stays on its sample
clock. Encoders place HLS keyframes on the shared program-time grid. The engine
can process mono, stereo and 5.1 program audio and produce the layouts selected
for each output.

RTMP and SRT listeners can switch automatically or be selected manually. NDI
and DeckLink capture sources use the same manual controls. The engine converts
capture frames to the program dimensions while preserving aspect ratio, and
keeps audio and video on a shared timeline. After a sustained loss of video, a
recovered source becomes available for a new manual takeover.
See the [live ingest guide](../../docs/live_ingest.md).

Native FFmpeg development libraries are required. Default features enable the
GPU desktop backend. `desktop-cpu` provides a CPU alternative; if both are
enabled, the GPU backend takes precedence. Use `--no-default-features` for
server-only builds. Optional `ffmpeg-filter` and `ffmpeg-device` features enable
the corresponding FFmpeg integrations. The `ndi-output` and `decklink-output`
features enable the corresponding [device backends](../devices/README.md).

Run server-side tests with `cargo test -p ff-engine --no-default-features --lib`.
The real-time tests can be isolated from other test load with
`cargo test -p ff-engine --no-default-features --lib input::tests::live_reception_ -- --test-threads=1`.
Examples live in `examples/`; `cargo bench -p ff-engine --bench libc_audio`
measures audio processing through the FFmpeg adapter.
