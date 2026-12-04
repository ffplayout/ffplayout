# Blackmagic DeckLink SDK interface files

See the [device crate README](../../README.md) for build and runtime setup.

These interface files come from the Blackmagic DeckLink SDK 16.6
([Blackmagic Design](https://www.blackmagicdesign.com/desktopvideo_sdk)).
The macOS and Linux headers came from the vendored SDK in Virtual DeckLink.
The Windows IDL files came from the SDK's `Win/include` directory in that
workspace. Each file retains its original copyright and redistribution notice.

Section 0.1 of the [DeckLink SDK agreement](https://downloads.blackmagicdesign.com/EULA/DeckLink/DeckLink-End-User-License-Agreement.pdf)
excludes the SDK include directories from the restrictions in clauses 1, 4.3,
4.4, 5, 7 and 8. Recipients may use and redistribute these interface files
under their original notices, with the notices intact. The SDK binaries,
driver, samples and documentation are distributed separately by Blackmagic.

The Unix build includes `DeckLinkAPIVideoOutput_v14_2_1.h` and its transitively
included headers. On Windows, MIDL generates the header and GUID definitions
from `DeckLinkAPI.idl`. That entry file keeps the original interface declarations
and GUIDs, and omits the streaming and unrelated compatibility library includes.
The six included IDLs are unchanged. When updating the SDK, apply the same
include selection to the new Windows entry file. The
`DECKLINK_SDK_INCLUDE` environment variable can point to an alternate SDK
include directory for the build target.
