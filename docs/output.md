ffplayout supports different output modes:

## Encoded output pacing

File playback uses one demux worker and separate audio and video workers for
decoding, resampling, scaling and composition. A container is read and demuxed
once; each decoder exclusively owns its codec context. Stream, HLS and CLI null
output also use separate audio and video encoder workers. Slow video codec work
therefore does not directly block audio codec work. Bounded queues apply
backpressure without dropping program packets.

File reading follows a continuous realtime program clock across clip boundaries. Like the current FFmpeg CLI `-re` implementation, the input
governor uses the slowest active stream's normalized DTS, allows an initial
500 ms lead and catches up at at most 1.05 times real time after falling behind.
The reference is FFmpeg's
[`readrate_sleep` implementation](https://github.com/FFmpeg/FFmpeg/blob/46d8f462ee/fftools/ffmpeg_demux.c)
and its [task scheduler architecture](https://github.com/FFmpeg/FFmpeg/blob/46d8f462ee/fftools/ffmpeg_sched.h).
Seek preroll does not count as program progress. Sparse video below two frames
per second allows at least one source frame interval of initial lead so frame
rate conversion can produce the intervening output frames. Live input uses its
source timing; desktop keeps its existing audio-driven rendering clock.

Compressed input queues are limited per track to 256 packets, 16 MiB and two
seconds of timestamp span. Processed frame queues, also used before encoding,
hold at most four video frames / 64 MiB / 200 ms, or 24 audio buffers / 2 MiB /
500 ms. Each bound applies independently. EOF drains delayed codec frames and
resampler samples; skip, restart and errors cancel and join the old clip's
workers before the next clip begins. External audio retains partial buffers
between requests and video loops.

The input coordinator normally keeps audio and video within 100 ms. When the
demuxer is blocked on the only remaining track and the opposite frame queue is
empty, it releases that constraint until the opposite track resumes. This lets
containers without a complete per-stream index reach EOF without a circular
wait between demux, decoding and the coordinator.

The coordinator and encoder handoff wait on queue activity rather than polling
every 10 ms. Queue changes, cancellation and playlist navigation notify a
generation-counted wakeup, so events between checking and waiting are retained.
The input stall deadline remains five seconds. Destination workers likewise wake
for queued media/control, muxer results, manual reconnect or their retry deadline.
Queue count/byte limits are checked before scanning timestamp bounds.

A dedicated output worker sorts compressed packets by DTS across tracks and owns
its destination's mux context. Stream and MoQ workers pace packets against their
media clock to smooth encoder bursts. HLS writes available packets without a second
realtime wait, allowing queued writes to catch up. Its continuous clock still
bounds file reading; parallel outputs retain the common 100 ms encoding lead. The mux
queue allows at most one second between its oldest and newest timestamps, 512 queued
packets and 32 MiB of queued payload, plus the packet currently being written.
Backpressure bounds each destination's delivery work. Parallel outputs isolate
destination errors and compressed-queue overload as described below. Normal finish
drains the queue and writes the trailer.

The mux worker releases the earliest packet once every active audio/video track
has reached its DTS. An idle timeout of 20 ms also releases short tails and live
input without requiring a fixed media lookahead.
Frame-threaded file decoding is limited to at most four threads (fewer at low
frame rates), so decoder-held frames cannot consume the entire read-ahead budget.
Recording keeps its unpaced muxer. A recording that is disabled by an error, such as
a full disk or an unreachable mount, does not affect the outputs and is opened again
once a minute; it resumes with a new file as soon as the directory is usable. Shared encoding owns codecs without opening
an intermediate destination. Parallel output instances are described below.

The program clock persists across clip boundaries and preserves the existing
deadline when its rate changes. Scheduled audio cuts and resampler tails stop
at the sample limit, avoiding an extra video padding frame at each clip boundary.

## Media ownership and modules

`playout/pipeline/` separates orchestration, demux, audio/video processing, the
read-rate governor and scheduling. `output/encoding/` owns codec contexts,
hardware upload, shared audio framing and encoder workers. `EncodingConfig`
describes encoding independently of a recording or transport; the former
`RecordingEncodeConfig` name remains available as an API alias.

`output/shared.rs` distributes encoded packets through bounded destination queues.
`output/delivery.rs` owns each destination's connection lifecycle; `output/mux.rs`
owns ordering, pacing and I/O. `output/diagnostics.rs` retains optional primary
video timing measurements without a Cargo feature. These engine modules do not
depend on MoQ. The application integrates that transport with its relay, native packet publisher
and browser endpoints under `crates/app/src/moq/`.

Normal finish closes producers, drains accepted media, flushes codec tails and
joins the auxiliary transport workers. MoQ reuses the same DTS ordering, pacing
and bounded packet queue, publishing frames directly without a container or local
TCP connection. After media drains, its auxiliary meter task stops. Dropping an
unfinished output cancels it and joins its workers.

The compressed delivery and mux queues each retain hard limits of 512 packets and
32 MiB. Their media timestamp span is not a backlog limit: audio and video can be
separated by encoder lookahead. Raw input/processing queues retain their time
budgets. Paced destinations reconsider pending packets when earlier DTS arrives,
so future audio does not hold up newly encoded video.

## Null (CLI only)

Use `--output null` to run the normal stream encoding pipeline in real time
without a network destination or an output file. FFmpeg's null muxer discards
the encoded packets. This process-local override uses the primary output's
effective encoding settings, ignores its network/muxer options and does not update the DB.
Starting without `--output` restores the stored active output. The null mode is
not available through the frontend or configuration API.

MoQ is a regular output instance. Add it under **Outputs**, select own encoding or
an existing output/variant, and save to apply it to the running parallel pipeline. CLI null output
remains a temporary override of the entire configured output collection.

## Stream

The streaming output can be used for classic FFmpeg output URLs such as **RTMP**. Other URL types may work if the linked FFmpeg libraries support the muxer and codec combination, but RTMP is the primary tested streaming target.

**Remember that you need a streaming server as a destination if you want to use this mode.**

For the integrated Player’s program preview over WebTransport or WebSocket,
see [MoQ program preview](moq.md). MoQ is built in and supports packet reuse or
separate encoding. Internal and public playback share one Vue component.

Custom FFmpeg output formats and codec combinations, including hardware devices
such as DeckLink, are not all tested by ffplayout. An unsupported format, codec,
pixel format, or device combination can fail when the playout starts. Verify the
combination with the FFmpeg libraries linked by your ffplayout build before
using it in production.

For example, you can use:

- [SRS](https://github.com/ossrs/srs)
- [OvenMediaEngine](https://www.ovenmediaengine.com/ome)
- [Nginx-RTMP](https://www.digitalocean.com/community/tutorials/how-to-set-up-a-video-streaming-server-using-nginx-rtmp-on-ubuntu-20-04)
- [Ant-Media-Server](https://github.com/ant-media/Ant-Media-Server)

Of course, you can also use media platforms that support streaming input.

### Forwarding a live ingest

Under **Settings → Outputs**, add or edit a **Stream** output. Set **Media
source** to a saved live listener and enter the destination URL. The listener's
entry under **Ingest** links to each of its configured destinations.
Forwarding works while the listener is on standby, including while the channel
plays a playlist or another live input. The program's overlays and audio
processing stay on the program path.

- **Automatic** copies each compatible track and transcodes the tracks that
  need conversion. Selecting an explicit output size also transcodes video
  when the incoming size differs.
- **Copy only** forwards encoded packets and reports an error if a track
  cannot be copied. Set the output to inherit resolution to preserve the
  incoming dimensions.
- **Transcode** encodes the incoming tracks with the output's codec settings.
  Destinations with the same source and equivalent processing settings can
  share a transcoder while keeping independent connections.

The supported targets are RTMP with FLV, and SRT or UDP with MPEG-TS.
SRT/MPEG-TS with H.264 video and AAC audio can be forwarded to RTMP/FLV in
**Copy only** mode. Compatibility checks use the incoming codec parameters and
the selected container. Destination-specific constraints can still cause
delivery to fail.

Save to add, edit, enable, disable or remove a forwarding destination while
the channel and listener are running. Changing a destination restarts its
own connection. A destination waits for the publisher and, for video, a
usable keyframe. Publisher disconnects return it to waiting for input, and
delivery failures retry every 15 seconds for up to three minutes. After
retry exhaustion, use **Reconnect** in Outputs. Reassign or remove dependent
destinations before deleting a listener.

The output configuration API uses `forward_listener_id` and `forward_mode`
(`auto`, `copy` or `transcode`). A null listener ID selects the playout
program. Forwarding is experimental.

### Container metadata

The advanced output settings accept global container metadata as key/value
pairs. For example, `title` and `copyright` can identify a recording or stream.
For MPEG-TS, set `service_name` and `service_provider` to advertise the DVB
service description. These tags are separate from muxer and protocol options.
An empty map preserves FFmpeg's defaults. Which other tags survive depends on
the selected muxer; HLS playlist tags are not generated automatically from
container metadata.

### Protocol options

Advanced stream settings include a protocol-option map. These values are
applied while FFmpeg opens the network transport and are separate from muxer
options such as MPEG-TS or FLV settings. Common examples are an SRT latency of
`2000000` microseconds and a UDP packet size of `1316` bytes.

Supported transports are RTMP/RTMPS, SRT, UDP, and custom TCP or HTTP(S)
outputs. Available scalar output options are taken directly from the selected
protocol's metadata in the linked FFmpeg build, without a separate option-name
allowlist. Options belonging only to a child protocol are not accepted implicitly.

Custom TLS URLs do not currently support the additional protocol-options field;
existing URLs without these options remain usable.

Unknown options, values outside FFmpeg's supported ranges, protocol mismatches,
and ffplayout-managed timeout options are rejected before the output is
restarted. Protocol options cannot be used for HLS, desktop, or local-file
outputs. SRT passphrases and other values are stored and returned unchanged by
the authenticated configuration API; protect access to ffplayout and its
database accordingly.

Option types, numeric ranges, and symbolic values are validated using the
linked FFmpeg libraries without connecting to the destination. ffplayout also
protects the output lifecycle: listener mode is not allowed in protocol options,
timeouts remain managed, and SRT connection and close waits are limited to ten
seconds. Transport-specific constraints not represented in FFmpeg's metadata
(such as passphrase requirements) are checked only when the transport opens,
not when saving. Unused user options also cause an error on open.
Do not add whitespace to option names. String values,
including leading or trailing spaces in passphrases, are preserved.

For SRT, UDP, and TCP, conflicting values in the URL query and protocol options
are rejected, including supported option aliases. Configure each setting in
only one place, or use identical values in both. HTTP(S) and RTMP(S) queries
remain application parameters and are not compared with protocol options.
Existing URLs without additional protocol options remain unchanged.

## Desktop

In desktop mode, ffplayout renders directly through the engine's native
`winit`/`pixels` output with audio provided by CPAL. `pixels` uses `wgpu` for
GPU-backed YUV-to-RGB conversion, scaling, composition, and presentation. The
desktop renderer uploads Y, U, and V planes directly instead of building a
full-frame CPU RGB buffer. You need a desktop session and a build with the
`desktop` feature enabled; no external **ffplay** process is used.

For systems where the GPU renderer is not usable, build with the optional
`desktop-cpu` feature. It replaces `pixels` with the CPU-only `softbuffer`
renderer:

```bash
cargo build -p ffplayout --features desktop-cpu
```

The desktop window has these controls:

- `F`: toggle fullscreen.
- `Esc`: stop desktop playout.
- Left and right arrow keys: decrease or increase volume. Holding a key repeats the adjustment and shows the volume slider.
- `S`: toggle WebVTT subtitle rendering.
- `E`, `R`, `T`: previous clip, reset the playlist state, next clip.
- `H`: show or hide the desktop keyboard shortcuts.

## NDI

Add an **NDI** output in **Settings → Outputs** and enter the source name
receivers should discover. The sender publishes progressive UYVY video and
stereo PCM with timecodes from the program clock. Enabled NDI outputs must use
distinct source names across all channels. Resolution changes reuse the sender.
An independent recording continues if the NDI sender fails.

The `ndi-output` Cargo feature is enabled by default in ffplayout and included
in the Linux glibc, macOS and Windows release builds. The fully static Alpine
build uses its own feature set. For a custom build without NDI, use
`--no-default-features` and select the other features you need.

Install the NDI 6 runtime on the playout host to use NDI. ffplayout loads it
when discovering sources or opening an input or output. Set
`NDI_RUNTIME_DIR_V6` to an absolute directory if the runtime is installed in a
custom location. Linux requires a glibc build with dynamic library loading.
See [NDI input](live_ingest.md#ndi-and-decklink-input) for manual takeover.

## DeckLink SDI

DeckLink is included in standard ffplayout builds on macOS, glibc Linux and
Windows MSVC. Custom builds with `--no-default-features` can enable it with
`--features decklink-output`. The fully static musl build omits DeckLink.

Source builds use the included SDK interface files and a C++ compiler. Windows
also uses `midl.exe` from the Windows SDK. Official Windows builds link the
Visual C++ runtime statically. Install Blackmagic Desktop Video on the playout
host for physical SDI input or output. ffplayout tries to load the driver when
discovering devices or opening a DeckLink input or output. Other outputs work
without the driver. See [DeckLink input](live_ingest.md#ndi-and-decklink-input)
for manual takeover.

In **Settings → Outputs**, add a device output and select **DeckLink SDI**.
Choose a discovered device. ffplayout stores its persistent ID when the driver
provides one. The dropdown marks devices that require a different program rate.
You can change the device and program frame rate together on the Outputs page.
Refresh outputs and devices to rediscover hardware without reloading the page.
Use manual entry to specify an offline device by ID or unique display name.
The output scales to **1920×1080** and sends progressive UYVY at the channel
program's frame rate with embedded **16-bit stereo PCM at 48 kHz**. Supported
rates are 23.976, 24, 25, 29.97, 30, 50, 59.94 and 60 fps, subject to the selected
device's capabilities.
The program frame rate selector disables rates unsupported by any detected,
enabled DeckLink output. Previously saved custom rates remain visible.
Saving a configuration checks the rate against the capabilities of detected
devices. If a device is offline, its capabilities are checked when it opens.
Mono is duplicated to stereo and 5.1 is downmixed. Video and audio use the same
program clock and are scheduled on the card after a short preroll. To compensate
for drift between the program and the card's clock, ffplayout can repeat or skip
an image and adjust the audio sample count on the same timeline.

On macOS and Linux, set `FFPLAYOUT_DECKLINK_LIBRARY` to an absolute path to
override the DeckLink runtime. This also lets you test with `virtual-decklink`
without installing its replacement framework. The following macOS example
runs the playout worker test with a built copy in the adjacent repository.

```sh
FFPLAYOUT_DECKLINK_LIBRARY="$PWD/../virtual-decklink/build/libDeckLinkAPI.dylib" \
FFPLAYOUT_DECKLINK_TEST_DEVICE='Virtual DeckLink' \
  cargo test -p ff-engine --no-default-features --features decklink-output \
  --lib decklink_worker_runs_with_program_clock -- --ignored
```

## HLS

In this mode, ffplayout writes an HLS playlist and media segments into the configured public directory. HLS is commonly used for browser playback and works well with web servers or CDNs.

HLS output is currently the default, mostly because it works out of the box and
doesn't need a streaming target. By default, it writes playlists and segments
to `live/` below the configured channel public directory. The built-in preview
URL is `/public/{channel-id}/live/{playlist}`; for example,
`/public/1/live/master.m3u8`.

Leave the channel's **Preview URL** blank to use the built-in HLS preview
automatically. The Player selects the base rendition playlist or the master
playlist from the enabled HLS output. A custom URL can point to an external
server or a specific rendition.

Select **Native** and set **HLS upload URL** to an HTTP(S) directory such as
`https://origin.example/live/channel1/` to publish directly via PUT. The
packager waits for the origin to confirm the entire set of renditions before
publishing the media playlists. The master playlist follows the media
playlists. On reconnect or restart the packager reads the existing playlists
with GET. A compatible, aligned window keeps its media playlist URLs and
sequence history. The first new segment starts a discontinuity. If the origin
returns a missing resource or denies or does not implement GET, the packager
publishes a fresh window. Incompatible windows and playlists that are too
large or contain invalid UTF-8 also start fresh. Temporary GET failures
such as HTTP 503 use normal output retry.

When a fresh window uses a master, it gets new media playlist URLs. The
master switches only after the new playlists are available. ffplayout's
live preview reloads the master if playback stalls. Other players may need
to reload the master too. Use the master URL for playback when the output
generates one.

Leave the field empty to write local HLS. For an HTTP output, set the
channel's **Preview URL** to the playback URL exposed by the origin or CDN.

The directory URL must end in a slash and may not contain a query, fragment,
credentials, or percent escapes. The origin must accept PUT for the generated
filenames. ffplayout reserves each upload directory for one active output
within an instance. Use separate directories for publishers on different
instances too. Configure retention on the origin, including superseded media
playlists. Segment filenames use a time-based starting number above the
names referenced by retained playlists. The packager also reserves numbers
before upload within the process. After a process restart, avoiding collisions
with uploaded files that were never advertised still depends on the system
clock. The API stores this URL as `hls_http_url` in the output's muxer options.

Expand **HLS upload** in the HLS output editor to configure
**Upload authentication**. Saving authentication requires an HTTPS upload URL.
The uploader uses the same credentials for GET and PUT.

| Method | Fields in the output editor |
| --- | --- |
| HTTP Basic | Username and password variable |
| Bearer | Token variable |
| Custom headers | Header names and a variable for each value. For Bunny Storage on channel 1, use `AccessKey` and `FFPLAYOUT_HLS_1_BUNNY_KEY`. |
| AWS SigV4 | Region, signing service (usually `s3`), access key ID and secret key variables, and an optional session token variable |

Set the credential values in the ffplayout service environment, for example
through a systemd `EnvironmentFile` or the container environment. Names must
start with `FFPLAYOUT_HLS_<channel_id>_`. A channel administrator can use that
channel's variables for any HTTPS upload destination they configure. Use
credentials scoped to the intended origin and prefix. Restart ffplayout after
changing the service environment. The API stores the authentication settings
as a JSON string under `hls_http_auth` in the output's muxer options. The
database and configuration export contain the references. Changing or removing an existing upload URL in the editor clears the
authentication settings.

Enable read access to playlists and fMP4 initialization files to resume the
existing window. The origin must retain the media advertised by readable live
playlists.

The base stream is configured directly in the output settings. Additional HLS
variants extend the base stream as adaptive renditions. A master playlist is
generated when additional variants, WebVTT subtitles, or shared audio are enabled.

By default, each video rendition contains muxed audio. Renditions with matching
audio settings reuse one encoder and mux its packets into each rendition.

To publish one AAC playlist shared by all video renditions, select **Native**
and enable **Shared audio track** in the HLS settings. The shared track uses
the base output's audio bitrate unless the stereo track overrides it. This
works with MPEG-TS (H.264) and fMP4. For API
configuration, the switch is stored as `hls_shared_audio=1` in the muxer
options. Changing the switch starts a fresh live window. Use the master
playlist for playback with shared audio. The audio playlist is named
`audio.m3u8`, with segments named `audio_*`. With shared audio enabled,
`audio` is reserved as a rendition name.

With **5.1** selected for program audio, native HLS can publish **Stereo + 5.1**
in both containers. The master playlist offers stereo by default and 5.1 as a
second track in `audio_51.m3u8`. All video renditions share both tracks. In the
output editor, each track has its own language, title, encoder settings and
optional channel mapping. Independent SRT outputs can also use **5.1** by
itself. Packet-copy recordings can select the 5.1 track of a dual-track output.

**It is recommended to serve the HLS stream with nginx or another web server,
and not with ffplayout (which is more meant for previewing).**

The integrated MoQ output supplies the program preview on the **Player** page.
It also provides a public preview at `/moq/player?channel=1`
when public access is explicitly enabled for that output (off by default).
See [MoQ program preview](moq.md) for configuration and transport.

### Native packager

For live subtitles with hls.js or Video.js 10 using hls.js, use the native
packager with `hls_flags=program_date_time` to write matching
`EXT-X-PROGRAM-DATE-TIME` timestamps in both video and subtitle playlists.
FFmpeg currently omits these timestamps from the subtitle playlist, which can
cause subtitles to disappear during continued playback. See
[live subtitle compatibility](closed_captions.md#live-subtitle-compatibility).

New HLS outputs store `ffplayout_packager=native` by default. Existing
local outputs without an explicit selection continue to use FFmpeg. Select
**Native** or **FFmpeg (Legacy)** in the HLS settings, or set
`ffplayout_packager` to `native` or `ffmpeg` through the API. HTTP upload
requires the native packager. Switch existing FFmpeg upload targets to
**Native** before starting them.

The default native settings include `hls_flags=program_date_time`. The web
interface also adds this flag when switching to Native unless flags are
already configured. Remove the option to disable the timestamps.

The native backend supports local MPEG-TS with H.264/AAC and fMP4 with H.264, HEVC or AV1
with AAC. Both containers support adaptive variants and WebVTT with
`X-TIMESTAMP-MAP`. The native backend defaults to MPEG-TS for H.264 and fMP4
for HEVC and AV1. Use `hls_segment_type=fmp4` to select fMP4 for H.264.
Selecting a different backend recreates only that output. The selection is
stored with existing output options and survives restart.

The engine supports A/B comparisons in separate directories using the same
encoding source; integration tests cover this. Application configuration still
allows one enabled HLS output per channel. Use the selector for sequential
comparisons in the web interface. Never run two writers against the same playlists.

The native backend supports segment durations of 1–60 seconds and
playlist sizes of 1–10000. Segments removed from the live playlist remain
available for their duration plus the longest observed playlist window.
`hls_delete_threshold` also sets a minimum reserve of unreferenced segments.
Unsupported codec/container options are rejected.
See [architecture and limitations](development/hls-packager.md).

Switching packagers starts a fresh window. The old playlists remain available
until the replacement has media for all renditions, and their referenced files
remain available for the retention period. Restarting with the same packager
can resume a compatible window.

## Stream copy

Enable **Stream copy** under **Processing** to remux source packets in Playlist or Folder mode. Restart the channel to apply the change. The copy pipeline
uses the input codec, dimensions, frame rate, and audio configuration rather
than the configured encoder settings. Clear any encoder options and audio
track overrides before enabling it. Volume must be 100% and loudness
processing must be off. Copy mode rejects live takeover, recording, output
devices, external clip audio, and graphics or text overlays.

Folder mode follows the channel's file order, shuffle setting, and file watcher.
It skips files that cannot be probed or have no usable video or duration.
If a source fails compatibility checks before output starts for that clip,
the player skips it and keeps the output clock running. Previous searches
backwards through the folder. If a full pass yields no playable file, the
channel retries with backoff. Output errors and failures after a clip has
started use the normal channel recovery path.

Copy mode selects the first video track and the configured source audio track
number, counting audio tracks from 1. In-points use the
preceding video keyframe, so prepare source cuts at independent keyframes for
precise scheduling. Out-points use whole packets. A configured filler file must have
compatible video parameters to cover a short video tail.

For native HLS copy, use closed GOPs with aligned keyframes across all variants
at least as often as the segment duration. If a seek, a shortened filler or a
broadcast-day change would make a segment too long, ffplayout cuts at the last
usable common keyframe before the target. For example, a 5.64-second filler
can be followed by regular six-second segments. If no valid cut is possible,
ffplayout skips the affected video and audio together and marks the next
decodable segment with `EXT-X-DISCONTINUITY`. Repeatedly oversized GOPs can
therefore leave gaps in playback. If video advances for twice the permitted
segment duration without a new publication, the affected output reports
`failed`. It keeps looking for a usable cut and returns to `running` when
it publishes the next segment set.

By default, native HLS copy supports one video variant, with muxed or shared audio. Changes in
track parameters create an HLS discontinuity and, for fMP4, a new initialization
segment. MPEG-TS uses H.264 and AAC. Native fMP4 can copy H.264, HEVC or AV1 with
AAC or Opus when the destination player supports the combination. **Allow
codec changes** is an explicit opt-in for native fMP4 with muxed audio. The
player must support the codecs and their transitions during playback. Test
the intended devices and browsers before using mixed-codec playlists. A local
FFmpeg playback test failed to decode across H.264/HEVC and AAC/Opus transitions
even though the individual fragments decoded successfully.

Two options are available for a channel with one native HLS output. Enable one
or both options under the output's HLS settings.

- **Transcode incompatible clips** derives the output codec families, dimensions,
  frame rate and sample rate from the first clip. It supports H.264, HEVC and
  AV1 video plus mono or stereo AAC or Opus. Native MPEG-TS output still uses
  H.264 and AAC. A later incompatible local clip is transcoded and published
  with a discontinuity in the same HLS output. Compatible clips are copied.
  Fallback sources can have one video track and multiple audio tracks.
  ffplayout uses the configured source audio track number when transcoding.
  The FFmpeg build must provide the matching encoder: libx264, libx265, SVT-AV1 or
  libaom-av1 for video, and AAC or libopus for audio.
- **Keep HLS source variants** reads local or HTTP(S) master playlists with up
  to eight aligned fMP4 or MPEG-TS variants. HTTP(S) variant copy requires a
  finite source playlist. The master can provide muxed audio or a common
  group of up to eight separate audio renditions. Packet copy preserves each
  rendition's audio, name, language and selection flags when a group has
  multiple tracks. It also preserves video variant order, bandwidth and resolution. ffplayout
  reads missing MPEG-TS parameters from compressed packets. Keep the output
  directory separate from the source master and its rendition playlists.
  Across clips, the playlist names, audio
  groups and codec parameters must match for packet copy, and each variant
  must cover the scheduled interval. Use aligned keyframes for clip boundaries. The output
  is `master.m3u8`. A program with single-stream sources continues to use the
  normal copy path. Source variant copy on its own requires source audio track 1.

With transcode fallback enabled, select **Use configured output profile**
to set the encoding profile for a single rendition or a fixed ladder.
**Keep HLS source variants** can be enabled separately to copy compatible
source ladders. Enabling both original options also selects the configured
ladder for existing configurations. Set the base resolution, program frame rate, video and audio encoders, encoder options
and bitrates. Add up to seven additional variants with their own resolutions and
bitrates. Each additional variant can override the frame rate, sample rate
and channel layout. The frame rate cannot exceed the program rate and must
align with the program clock at every segment boundary. For example, 25 and
15 fps can share a two-second segment grid. Supported sample rates are 32,
44.1 and 48 kHz, subject to encoder support. Layouts are mono, stereo and
5.1. Shared audio uses one common format. The selected encoders apply to
every variant. MPEG-TS uses H.264
and AAC. fMP4 supports H.264, HEVC or AV1 with AAC or Opus. Enable shared
audio to encode one stereo track for the whole ladder.

The API stores each additional variant as a string. For example,
`low:640x360:800k:96k:15:44100:mono` selects 15 fps and 44.1 kHz mono.
Omitted fields use the existing program defaults.

An ordinary media file can start the output. ffplayout transcodes it once
through the program decoder and encodes the configured variants on a common
clock. A compatible HLS master with variants in the configured order,
matching codecs, frame rate, resolution and audio topology can then be
copied if the in-point is a common keyframe, the packets cover the
requested interval through the out-point, and common keyframes meet the
configured segment duration. For long VOD clips, ffplayout checks the first
GOP, the interval between common keyframes around the midpoint and the
end of the requested interval. The
packager checks segment alignment during playback. A gap between probe
windows may therefore surface only during playback.
ffplayout transcodes the first variant and its
associated audio when these conditions cannot be verified within the packet
probe budget. When the source audio track number is greater than 1, ffplayout
transcodes the first variant with the selected track. For a master with a
single alternate audio rendition, the track number applies inside that
rendition. If the first variant's audio group lists multiple alternatives,
the number selects a rendition in manifest order and ffplayout transcodes its
first audio track. At most one rendition in that group may omit its URI.
Multiple embedded renditions cannot be mapped unambiguously to audio streams.
The output audio layout still follows the output settings.

With shared audio enabled, **Additional HLS audio tracks** adds up to seven
tracks to the fixed ladder. Assign each track a source ordinal, a title and
an optional language. The existing source audio track setting selects the
default track. Additional tracks reserve the playlist names `audio_2` through `audio_8`
as needed. For ordinary files the ordinal selects an embedded track.
The fixed ladder uses the first video track and reads embedded audio from
the same input. When a clip repeats, the selected audio tracks restart with
the video, including separate HLS audio renditions.
For a master with multiple alternate audios it selects a rendition from the
first variant's group. An unavailable additional track plays silence for
that clip. The output keeps the same names, sample rate and stereo layout
across transcode clips. A source master whose track order and parameters
match the configured ladder can still be copied.
Subtitle and closed-caption groups in the source master are ignored when
using a fixed ladder.
The output names, resolutions, codec families and bitrates come from the
configuration throughout.

For a channel with one RTMP, SRT or UDP output, **Transcode incompatible
clips** is available in the stream output settings. It derives the encoding
profile from the first compatible clip and uses it to transcode incompatible
local clips. The destination muxer must support the resulting codecs. On a
track configuration change or when entering a fresh encoder, ffplayout reopens
the muxer. It preserves the program clock across the transition. If the
receiver briefly refuses the connection, ffplayout retries up to twice. RTMP
and SRT receivers must accept a new connection, so viewers may see a brief interruption.
UDP uses the MPEG-TS discontinuity indicator when the muxer reopens.

The output status shows whether Stream copy is running, the selected audio
track and the source codecs. For a known incompatible stream muxer, the
destination fails before ffplayout connects or opens the output file.
When a master playlist is present, its codec declaration covers the retained
HLS window if codec metadata is available for every part of it.

Audio gaps can be filled with pre-encoded AAC-LC silence at 44.1 or 48 kHz
(mono, stereo or 5.1) or Opus silence at 48 kHz (mono or stereo). A clip with no
audio track uses the established output audio configuration. A gap without
compatible filler produces a playback error. At the broadcast-day boundary,
the copy pipeline waits for the scheduled start if it has no compatible
filler. Each destination has a bounded queue. If a destination fails or its
queue fills, the other destinations continue. The failed copy destination
stays stopped until the channel is restarted.

## Multiple output instances

The **Outputs** configuration tab presents up to eight output instances as
stacked cards. Each card has a name, an enabled flag, runtime status, encoding
settings and destination options. Disabled cards retain their configuration.
HLS, Stream and MoQ can be added, edited, enabled, disabled or removed while the
parallel pipeline runs. Saving changes updates the affected destinations at the
next processed media frame; a paused pipeline applies them when playback resumes.
Other encoding groups continue. Migration 00007 preserves
existing selections and consolidates the new output-instance schema.

**General → Processing** defines the shared program resolution and frame rate.
Live inputs have their own **Ingest** tab. **Outputs** appears below **Recording**
in the settings navigation.
Each output can inherit the program resolution or select a different resolution.
Desktop dimensions set the window size; the renderer scales the shared program.
All outputs use the program frame rate. The API retains `output` and `outputs`
for compatibility, alongside an optional `program` format; the first enabled
output occupies the compatibility slot without appearing as primary in the UI.

Each instance has its own settings and delivery worker. All instances receive
one shared, processed program: playlist decisions, live takeover, overlays,
volume and loudness processing run once. Output resolutions may differ; frame
rates always match the shared program.

Each encoded output selects **Own encoding** or an **Encoding source**. Choosing
a saved Stream, MoQ or HLS output with its own encoding reuses its compressed video/audio
packets. HLS sources expose their base rendition and additional variants. Only
one HLS output instance is supported per channel; adaptive renditions belong to
that output. Own encoding remains independent even when another output happens
to use identical settings.

Dependencies resolve to the original encoder and rendition. Self references,
cycles, missing sources and incompatible container/codec combinations
are rejected. The UI offers compatible saved sources. Destination URLs, container
metadata and transport settings remain independent. A common closed GOP fits the
participating HLS segment intervals; codec headers support each container.

Adaptive HLS and WebVTT can supply shared encoded media. Packet-copy recording
can consume an output source without another encoder. Packet-copy recording
receives media directly from the encoding group and
continues through destination failures and reconnections without reopening its
recording muxer. Dedicated recording encoding remains separate. MoQ uses the same
`config_output` table as other outputs; no separate preview configuration remains.

`output/parallel.rs` owns the program clock and sends referenced program frames
to the encoding groups. Each raw encoding-group queue is limited to 128 messages
and 64 MiB. Timestamp gaps during live recovery do not count as queue backlog.
If all active encoding groups are full, each incoming audio/video frame may
wait up to 250 ms for consumer progress before normal overload handling applies.
This bounded backpressure absorbs live catch-up bursts without increasing the
queue budgets. If another group is ready, it proceeds immediately and the full
branch is isolated instead. Cancellation wakes a capacity wait immediately.
Shared profiles reference their compressed packets into separate
delivery queues, each limited to 512 messages and 32 MiB. Stream/MoQ
then use the bounded paced mux queue. HLS writes directly in its isolated delivery
worker without another queue or pacing stage. No destination owns the shared encoder.

With a visible logo, video is first scaled to the effective encoding resolution,
then composited. The decoded logo retains its configured pixel dimensions; its
position is evaluated against that output's width/height, keeping pixel offsets
from the edges. Encoders with the same resolution reuse the composited pixels
for that program frame. Each HLS group composites once at its largest rendition's
resolution, then scales that image for all smaller renditions. Logo size, position
and margins therefore remain proportional when a player switches quality.
The largest rendition need not be listed first. Other output resolutions
have independent scaler/compositor locks. The cache releases each image after
its last encoder takes a reference and is bounded by the existing frame lifetime;
live output changes clear unused scaler states. Hidden logos retain the direct
encoder scaling path. Shared-encoding destinations receive the already composited
compressed stream and never blend the logo again.
After live reception gaps, repeated video and silent audio are submitted in
timestamp order, preventing an artificial track lead while recovery fills the gap.
Opening, transport or mux failures disable only the affected destination; other
destinations keep using the profile. Encoder failure or raw queue overload affects
the whole encoding group. Compressed queue overload disables that destination
instead of resuming with a broken GOP. Destination failures retry 15 seconds after
each failed attempt, for three minutes after the first failure; blocking network I/O
retains its ten-second timeout. A successful mux write resets the failure window, so
a later outage gets a new three-minute window. After that window the output is
reported as failed, but an unattended channel still recovers on its own: attempts
continue with a delay that doubles from 30 seconds up to five minutes, for as long as
the channel runs. **Reconnect** starts a fresh fast round immediately for that
destination using its running configuration, without
restarting the channel or other outputs. Output settings use the live update path.
A failed encoding group (encoder error or raw queue overload) is started again
automatically while the other groups keep playing: after 5 seconds, then with a
delay that doubles up to five minutes; a group that ran for a minute starts over
with the short delay. Saving its output settings replaces it immediately. If every
group has failed, the channel supervisor restarts the playout. The button is
only available for live destination workers. If the program clock delivers no video
frame for 60 seconds after its first frame, a watchdog requests a channel
restart. FFmpeg network reads that support interruption observe this request.
The supervisor waits for the current worker to exit before it opens a new
playout. An uninterruptible operation can delay recovery: a read that hangs in
the kernel on a network mount (NFS, SMB) cannot be cancelled. Mount media with
options that return an error instead of waiting forever (for NFS `soft` with a
short `timeo` and `retrans`) and add `RequiresMountsFor=/path/to/media` to the
service. Even if every destination is offline,
the program and encoders continue and discard outgoing packets. Reconnected
outputs discard stale queued media and wait for a fresh keyframe for each rendition;
audio older than that keyframe is omitted. Normal shutdown drains the encoders before closing all
packet queues and joining delivery workers; abort cancels the outstanding work.

With desktop enabled, desktop audio drives program timing; at most one desktop
instance is allowed. Its frame sender distributes accepted program frames to the
other workers, including the logo, while the renderer retains its existing logo
path. Without desktop, the shared program clock permits 100 ms of encoding lead;
destination pacing and network I/O cannot throttle healthy branches. The application
keeps the program rate at 1.0; HLS no longer changes it based on playlist delta.
Short HLS write stalls are absorbed by bounded queues and caught up as data becomes
available. Sustained overload still exceeds those bounds; the existing configured
playlist stop threshold remains responsible for excessive schedule drift.

HLS playlists and segments retain the `live/` directory beneath the channel's
public directory. Recording copy sources refer to their enabled output instance;
dedicated recording remains a separate feature.

MoQ is always available as mode `moq`. It can be the only output and supplies
the program preview on the **Player** page. When public access is enabled, the
same preview is available at `/moq/player?channel=ID`. ffplayout supports one
MoQ instance per channel, H.264, HEVC, or AV1 with AAC or Opus, and requires `--listen` to start
the relay. Encoder names are unrestricted in the database; runtime codec
capabilities advertise the combinations validated for direct frame publication.
Additional codecs require encoder-initialization and browser-playback validation.

Private MoQ publication starts on Player demand and stops three minutes after the
last authenticated relay connection ends. Public MoQ publishes continuously while
enabled. Sleeping MoQ releases its delivery/publisher and unneeded encoder group;
other outputs and recording retain any shared encoding they still need. See
[demand-based publication](moq.md#demand-based-publication).

The existing outputs API includes `runtime_status` and `runtime_error` per
instance. The editor displays these separately from persisted settings. A
process-local `--output null` or another CLI output override replaces the whole
stored collection for that run without changing the database.
The CLI chooses the first active output of the requested mode in stored order,
then falls back to the first configured output and finally a legacy preset.
The selected output is enabled for this run even if it is disabled in settings.
Shared encoding sources and HLS variants are resolved before the other outputs
are removed, so the selected destination runs independently with its effective
encoding settings. `--output null` uses the primary output's effective encoding.

An enabled MoQ output is displayed first in the output editor and supplies the
program preview in the main Player window. Without an enabled MoQ output, the
configured HLS preview remains in use. Saving MoQ activation starts or stops its
delivery and publisher without restarting the channel.

### Live output changes

Disabling a destination stops its delivery worker. Its encoder remains alive if
another output or packet-copy recording needs it. A configured encoding owner can
therefore be disabled as a destination while still supplying media to its consumers.
When the last consumer is removed, its encoding group is stopped. All destinations
can be disabled while the shared program timeline continues.

Enabling a destination uses the current program position and waits for a keyframe;
it does not replay media from the period when it was disabled. Changes to destination
URLs, muxer options or metadata replace only that delivery worker. Changing an
owner's encoding settings recreates that encoding group and its dependent deliveries;
unrelated groups continue. Adding HLS to a shared group can also recreate that
encoder if the new segment interval needs more frequent keyframes. Removing a
destination retains a compatible shorter keyframe interval. Closing an old connection is isolated from program pacing,
and replacements of the same destination wait for the old writer to close.

Program resolution/frame rate, desktop window activation/settings and recording
configuration still require a channel restart. Encoder changes affecting the recording
owner also require a restart to keep the active recording coherent. Changes combined
with any restart-required setting are deferred together until that restart. A
desktop runtime keeps an empty parallel output branch available, so its first
encoded output, including demand-based private MoQ, can start without a restart.
The empty branch creates no encoder or delivery workers. Desktop is selectable
only when the backend includes `desktop` or `desktop-cpu`.

### Choosing an encoding source

MoQ, Stream and HLS each have one **Encoding source** selector; there is no separate
sharing checkbox. **Own encoding** shows resolution, codec, bitrate and encoder
options. Selecting another output hides these private settings and retains them
for switching back. For HLS sources, select the named rendition as well. Save a
new output before using it as a source. The UI offers outputs with their own
encoding; select the original owner directly. Existing source chains remain readable.

MoQ packet reuse supports H.264, HEVC, or AV1 video with AAC or Opus audio.
The MoQ editor can also use its own audio encoder while sharing the source
video. See [MoQ codecs](moq.md#codecs). Other outputs follow the codecs
supported by their muxer. Advanced transport, muxer and metadata settings
remain independently editable. Recording can copy inherited tracks from a
derived output. Its HLS source selector offers the derived output's single playlist.

Output settings stay expanded; advanced options are collapsible and initially
open when custom options are configured. Runtime status refreshes every five
seconds while the Outputs page is open. Missing status information is shown as
unknown. MoQ status comes from its native frame publisher.

Existing migration 0007 stores the source output ID and optional HLS variant.
The former `share_encoding` column is retained for reading old configurations;
it is synchronized from the selection on save and is no longer a user setting.
