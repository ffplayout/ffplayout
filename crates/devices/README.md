# ff-devices

Internal input and output backends for NDI and DeckLink SDI. Capture supplies
timestamped frames to the engine. Device output consumes decoded video and
audio on the program clock. The crate handles discovery, conversion, timed
delivery, and device lifetime.

| Cargo feature | Capture | Output | Runtime when used |
| --- | --- | --- | --- |
| `ndi-output` | Progressive video with mono, stereo or 5.1 PCM | Progressive UYVY video with stereo PCM | NDI 6 |
| `decklink-output` | Progressive 1080p SDI at the program frame rate with the first embedded 48 kHz stereo pair | Progressive 1080p UYVY over SDI with embedded 48 kHz stereo PCM | Blackmagic Desktop Video |

ffplayout enables both features by default. The crate has no default features
of its own. DeckLink builds on macOS, glibc Linux and Windows MSVC. It uses
vendored SDK interface files and a C++ compiler. Windows also uses MIDL from
the Windows SDK. The NDI runtime and the DeckLink driver load when discovery
or a device input or output needs them. [SDK interface files](third_party/decklink-sdk/README.md)

NDI output advertises the exact program frame rate. DeckLink uses the selected
card's supported 1080p mode. The application offers 23.976, 24, 25, 29.97, 30,
50, 59.94 and 60 fps where supported. The card schedules outgoing video and
audio on the same timeline. The engine manages manual takeover and input
recovery. See the [live ingest guide](../../docs/live_ingest.md#ndi-and-decklink-input).

Run the device unit tests from the workspace root:

```sh
cargo test -p ff-devices --features ndi-output,decklink-output --lib
```

See the [output guide](../../docs/output.md#ndi) for runtime paths and
[DeckLink emulator setup](../../docs/output.md#decklink-sdi).

To run the opt-in capture tests, set `FFPLAYOUT_TEST_NDI_INPUT` to the full
name of a running NDI sender or `FFPLAYOUT_TEST_DECKLINK_INPUT` to a device
with a 1080p25 stereo source. For the DeckLink emulator, also set
`FFPLAYOUT_DECKLINK_LIBRARY` to its absolute library path.

```sh
cargo test -p ff-devices --features ndi-output,decklink-output ndi_delivers_video_and_audio_on_one_clock -- --ignored
cargo test -p ff-devices --features ndi-output,decklink-output decklink_delivers_video_and_audio_on_one_clock -- --ignored
```
