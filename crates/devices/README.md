# ff-devices

Internal output backends for NDI and DeckLink SDI. The engine submits decoded
video and audio frames with timestamps on the program clock. The crate handles
device discovery, frame conversion, timed delivery and device lifetime.

| Cargo feature | Output | Runtime when used |
| --- | --- | --- |
| `ndi-output` | Progressive UYVY video with stereo PCM | NDI 6 |
| `decklink-output` | Progressive 1080p UYVY over SDI with embedded 48 kHz stereo PCM | Blackmagic Desktop Video |

ffplayout enables both features by default. The crate has no default features
of its own. DeckLink builds on macOS, glibc Linux and Windows MSVC. It uses
vendored SDK interface files and a C++ compiler. Windows also uses MIDL from
the Windows SDK. The NDI runtime and the DeckLink driver load when discovery
or an output needs them. [SDK interface files](third_party/decklink-sdk/README.md)

NDI advertises the exact program frame rate. DeckLink uses the selected card's
supported 1080p mode. The application offers 23.976, 24, 25, 29.97, 30, 50, 59.94
and 60 fps where supported. The card schedules video and audio on the same
timeline.

Run the device unit tests from the workspace root:

```sh
cargo test -p ff-devices --features ndi-output,decklink-output --lib
```

See the [output guide](../../docs/output.md#ndi) for runtime paths and
[DeckLink emulator setup](../../docs/output.md#decklink-sdi).
