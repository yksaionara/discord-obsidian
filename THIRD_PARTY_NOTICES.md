# Third-party notices

## WebAssembly plugins

Rencord uses [wasmi](https://github.com/wasmi-labs/wasmi) (MIT or Apache-2.0)
and [wasmparser](https://github.com/bytecodealliance/wasm-tools) (Apache-2.0
with LLVM exceptions) to validate and interpret external plugins.

## USRBG (the USRBG plugin)

The USRBG plugin (`crates/rencord/src/plugins/usrbg.rs`) is an independent
Rust implementation, ported for RustCord by MattiaPARRINELLO from the behaviour
of Vencord's
[USRBG plugin](https://github.com/Vendicated/Vencord/tree/main/src/plugins/usrbg)
(GPL-3.0, Copyright (c) 2023 Vendicated and contributors; authors AutumnVN,
katlyn, pylix and TheKodeToad) and the
[USRBG project](https://github.com/AutumnVN/usrbg) by AutumnVN. No Vencord code
is copied. The banner list and images are served by usrbg.is-hardly.online and
belong to their respective users and the USRBG project.

## FakeMessage (Rencord plugin)

Rencord's `FakeMessage` plugin recreates the behaviour of
[elioflex/fakeMessage](https://github.com/elioflex/fakeMessage), which is
licensed under GPL-3.0-or-later. That licence is incompatible with
RustCord's PolyForm Noncommercial licence, so no code was copied: the plugin
is an independent Rust implementation written from the original's documented
behaviour and its author is credited in the plugin's `authors`.

## Serein

Parts of RustCord are adapted from [Serein](https://github.com/ViceVerse-cz/Serein)
(commit a0e72cc), used under its MIT license (Serein is MIT OR Apache-2.0):

| RustCord file | Adapted from |
| --- | --- |
| `crates/discord/src/fingerprint.rs` | `crates/client-core/src/fingerprint.rs` |
| `crates/discord/src/settings_proto.rs` | `crates/discord-protocol/src/guild_folders.rs`, `activity_sharing.rs` |
| `apps/rustcord/src/login_view.rs` | `crates/platform/src/lib.rs` (`LoginView`) |
| `apps/rustcord/src/login-handoff.js` | `crates/platform/src/login-handoff.js` |
| `crates/voice/` (voice calls, Go Live) | `crates/discord-voice/`, `crates/client-core/src/screen.rs`, `crates/platform/src/audio.rs`, `apps/desktop/src/voice.rs`; file-by-file list, changes and the licences of its dependencies (davey, openmls, hpke-rs under MPL-2.0, libopus, cpal, OpenH264, windows-capture…) in [`crates/voice/NOTICE.md`](crates/voice/NOTICE.md) |

Design measurements for the profile card, upload tiles and dividers also follow Serein's UI.

```
MIT License

Copyright (c) 2026 Serein contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

Emoji images are [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0), loaded from jsDelivr.

## emojibase

`apps/rustcord/src/emoji_data.rs` (the emoji picker's list: Unicode's emoji in
order, by category, with the JoyPixels shortcode names Discord uses) is
generated from [emojibase-data](https://github.com/milesj/emojibase) 17.0.0
(MIT, Copyright (c) 2017-2019 Miles Johnson).

## emoji-data

`apps/rustcord/src/shortcodes.rs` (emoji shortcode names) is generated from
[iamcal/emoji-data](https://github.com/iamcal/emoji-data):

```
The MIT License (MIT)

Copyright (c) 2013 Cal Henderson

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## DPDFNet

Voice & Video's "Voice Isolation" (`crates/dpdfnet`) runs Ceva's
[DPDFNet](https://github.com/ceva-ip/DPDFNet), the trained model `dpdfnet2_48khz_hr`, with
Discord Obsidian's own Rust code. The weights are those of
[perennialtech/DPDFNet](https://github.com/perennialtech/DPDFNet) stored as half floats, and
the order of its calculations follows that repository's C runtime. Both are under the Apache
License 2.0, whose text is in `crates/dpdfnet/LICENSE`.

## nnnoiseless (RNNoise)

Voice & Video's "Automatically determine input sensitivity" (the speech detector in
`crates/voice/src/settings.rs`) uses [nnnoiseless](https://github.com/jneem/nnnoiseless)
0.5.2, a Rust port of Xiph's [RNNoise](https://gitlab.xiph.org/xiph/rnnoise), including
its trained model:

```
Copyright (c) 2020, Joe Neeman
Copyright (c) 2017, Mozilla
Copyright (c) 2007-2017, Jean-Marc Valin
Copyright (c) 2005-2017, Xiph.Org Foundation
Copyright (c) 2003-2004, Mark Borgerding

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of the Xiph.Org Foundation nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE FOUNDATION
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

Its FFT dependencies (easyfft, rustfft, realfft and their helpers) are MIT OR Apache-2.0
or MIT; see [`crates/voice/NOTICE.md`](crates/voice/NOTICE.md).

## sonora (WebRTC echo cancellation)

Voice & Video's "Echo Cancellation" (`crates/voice/src/echo.rs`) is WebRTC's AEC3, through
[sonora](https://github.com/dignifiedquire/sonora) 0.3.0, a pure-Rust port of WebRTC's audio
processing module (the crates sonora, sonora-aec3, sonora-agc2, sonora-ns,
sonora-common-audio, sonora-fft and sonora-simd):

```
Copyright (c) 2011, The WebRTC Project Authors. All rights reserved.
Copyright (c) 2016, Arun Raghavan and contributors. All rights reserved.
Copyright (c) 2026, dignifiedquire. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

  * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.

  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in
    the documentation and/or other materials provided with the
    distribution.

  * Neither the name of Google nor the names of its contributors may
    be used to endorse or promote products derived from this software
    without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

Its other dependencies are listed in [`crates/voice/NOTICE.md`](crates/voice/NOTICE.md).

## OpenH264

Go Live (screen sharing, `crates/voice`) decodes watched streams, and encodes when no
hardware encoder is available, with Cisco's [OpenH264](https://github.com/cisco/openh264),
compiled from source by the [openh264](https://github.com/ralfbiedert/openh264-rs) 0.9.8
crate (BSD-2-Clause, Ralf Biedert):

```
Copyright (c) 2013, Cisco Systems
All rights reserved.

Redistribution and use in source and binary forms, with or without modification,
are permitted provided that the following conditions are met:

* Redistributions of source code must retain the above copyright notice, this
  list of conditions and the following disclaimer.

* Redistributions in binary form must reproduce the above copyright notice, this
  list of conditions and the following disclaimer in the documentation and/or
  other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

The copyright licence does not cover H.264 patents. Cisco pays the MPEG LA royalties only
for its own prebuilt OpenH264 binaries; a build from source, as here, carries no such
licence. The list of screens and windows to share uses [windows-capture](https://github.com/NiiightmareXD/windows-capture)
2.0.1 (MIT); the hardware encoder is NVIDIA's (through its driver) or Windows' own Media
Foundation.

## NVIDIA Video Codec SDK header

Go Live calls NVIDIA's encoder through types generated from `nvEncodeAPI.h` (Video Codec
SDK 12.0, as packaged by FFmpeg's nv-codec-headers), in `crates/voice/src/nvenc_sys.rs`:

```
Copyright (c) 2010-2022 NVIDIA Corporation

Permission is hereby granted, free of charge, to any person obtaining a copy of this software
and associated documentation files (the "Software"), to deal in the Software without
restriction, including without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING
BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

## BoringSSL

RustCord's connection to Discord (`crates/discord`: the API and the gateway) is made with
[BoringSSL](https://boringssl.googlesource.com/boringssl), Google's TLS library, the one Chrome
uses, so that the connection looks like the browser RustCord names. It is compiled from source by
the [btls-sys](https://github.com/0x676e67/btls) crate, taken from its own repository (commit
129887582a53), and used through [wreq](https://github.com/0x676e67/wreq) 0.16.5 and wreq-util 0.2.1
(all Apache-2.0). `crates/vendor/wreq` is wreq 0.16.5 (its licence text is in the folder) without its
examples and tests and with two changes: it can put a random value in front of the signature
algorithms (`src/tls.rs`), and it spells the WebSocket's `Connection: Upgrade` as Chrome does.
BoringSSL is under the [Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0); its
`third_party/fiat` code (fiat-crypto) is MIT OR Apache-2.0 OR BSD-1-Clause.

## Firefox Translations (the Translate plugin)

The Translate plugin translates on your PC with [fxtranslate](https://github.com/gregtatum/translations)
0.5.1, Greg Tatum's Rust reimplementation of the Firefox Translations engine (Bergamot/Marian),
used unchanged under the [Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/); its source is
at that address and on [crates.io](https://crates.io/crates/fxtranslate). The models it runs are
Mozilla's [Firefox Translations models](https://github.com/mozilla/translations), also MPL-2.0. They
are not in RustCord's download: `apps/rustcord/assets/translate/models.tsv` lists them (names, sizes
and SHA-256s, from Mozilla's Remote Settings), and each is fetched the first time it's needed.
Which language a message is in is told, as Firefox Translations tells it, by fastText's language
identification model `lid.176.ftz` ([fastText](https://fasttext.cc/docs/en/language-identification.html),
Meta, [CC BY-SA 3.0](https://creativecommons.org/licenses/by-sa/3.0/)), fetched the same way from
Mozilla's Remote Settings and run by RustCord's own reader (`apps/rustcord/src/translate/langid.rs`);
when it can't be downloaded, by [whatlang](https://github.com/greyblake/whatlang-rs) 0.18 (MIT).

## Unicode CLDR (dates and language names)

`apps/rustcord/src/dates/cldr.rs` (month and weekday names, AM/PM words and date patterns for
Discord's 32 languages) is generated by `cldr.mjs` from the [Unicode CLDR](https://cldr.unicode.org)
48 data in ICU 78.3, read through Node's `Intl`, and so are the Translate plugin's language names in
`apps/rustcord/i18n/`. Unicode License v3:
Copyright © 1991-2025 Unicode, Inc. Unicode and the Unicode Logo are registered trademarks of
Unicode, Inc. in the United States and other countries.

## Moment.js locales (dates)

The relative day words in `apps/rustcord/src/dates.rs` ("Today at", "gestern um", "ayer a las"…,
which Discord web takes from moment.js) are copied from [Moment.js](https://momentjs.com)'s locale
files, MIT licensed: Copyright (c) JS Foundation and other contributors.

## mediaremote-adapter (the approach of the macOS Now Playing helper)

`crates/nowplaying-mac-helper` reads macOS's Now Playing the way
[mediaremote-adapter](https://github.com/ungive/mediaremote-adapter) does (BSD-3-Clause, by
Jonas van den Berg and contributors): from inside Apple's `/usr/bin/perl`, with the MediaRemote
function names it declares. The code is RustCord's own.

## Simple Icons

The platform logos directly in `apps/rustcord/assets/connections/` (the `.svg` files shown
beside profile connections and in "Member Since") are from [Simple Icons](https://simpleicons.org)
13.21.0, released under [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/).
(Its `add/` and `tile/` folders are covered under "Discord's artwork and fonts" below.)
The logos themselves remain trademarks of their owners; RustCord only uses them
to say which service an account is on, as Discord does.

## egui, eframe, egui_glow, egui-winit and epaint

`crates/vendor/egui`, `crates/vendor/eframe`, `crates/vendor/egui_glow`,
`crates/vendor/egui-winit` and `crates/vendor/epaint` are
[egui, eframe, egui_glow, egui-winit and epaint](https://github.com/emilk/egui) 0.29.1
(MIT OR Apache-2.0, Copyright (c) 2018-2021 Emil Ernerfeldt; their licence texts are in
each folder), changed so text looks as it does in Chrome and so the window costs less CPU:

- egui (`src/text_selection/text_cursor_state.rs`): the keyboard's steps by word and a
  double-click find the words of every script, by the rule of Discord's message box. The hint
  of an empty text field is weak too where the style has one colour for all text
  (`src/widgets/text_edit/builder.rs`, `src/widget_text.rs`).

- eframe (`src/native`): a frame that would look the same as the one on screen is not
  tessellated, drawn or presented again (and the next frame waits for the display's refresh),
  the parts of a frame that stay as they were keep their triangles (`meshes.rs`), raw mouse
  motion and most of the pointer's moves no longer wake a frame (`pointer.rs`), new pictures of
  what plays are drawn without the UI's code (`App::show_pictures`), and windows are drawn with
  Direct3D 11 on Windows (`graphics.rs`, through RustCord's own `crates/egui-d3d11`).
- egui_glow (`src/painter.rs`, `src/shader/fragment.glsl`): the font atlas's coverage gamma
  (0.45 in the atlas, 0.40 applied in the shader), LCD subpixel text through dual-source
  blending (GLSL 3.30), a mipmap bias for downscaled images, a frame's meshes uploaded in one
  buffer, without repeating texture, clip and uniform calls that change nothing, and textures
  that take a video's frames as they are.
- egui-winit (`src/lib.rs`): text typed with AltGr stays Ctrl + Alt on Windows, a paste with
  no text on the clipboard is an empty paste off Windows, the pointer's moves between frames
  are added up, and the system is told where the text input is only when it moved.
- epaint (`src/text`, `src/emoji.rs`, `src/text/hinted.rs`): font sizes and glyph advances are
  not rounded to whole pixels, GPOS kerning, TrueType hinting (through skrifa), colour
  emoji glyphs, shaping for Arabic and other joining scripts (through rustybuzz) and
  right-to-left text (through unicode-bidi), and images can be a video's frames
  (`src/image.rs`); it gained the skrifa, ttf-parser, rustybuzz and
  unicode-bidi dependencies for this. rustybuzz (a Rust port of HarfBuzz) and unicode-bidi are
  MIT licensed (unicode-bidi: MIT OR Apache-2.0) and come from crates.io.

## cpal

`crates/vendor/cpal` is [cpal](https://github.com/RustAudio/cpal) 0.18.2 (Apache-2.0, its licence
text is in the folder), changed for Windows (`src/host/wasapi`) and without its examples: microphone sound Windows
flags as silent is silence, a microphone also opens in formats it has to be converted to, a
microphone Windows blocks is told apart from one that is missing, and the default speaker and
microphone still open after a sound device was unplugged. For Linux (`src/host/pulseaudio`), PulseAudio
is reached over one shared connection under RustCord's name, its default devices are the server's
to place and a silent microphone doesn't hold up the call.

## arboard

`crates/vendor/arboard` is [arboard](https://github.com/1Password/arboard) 3.7.0 (MIT OR Apache-2.0,
its licence texts are in the folder) without its examples, changed for X11
(`src/platform/linux/x11.rs`): copied text is handed over under every name it is offered by, so
programs on Wayland can paste it.

## Discord's artwork and fonts

RustCord reproduces Discord's interface, and these files are Discord's (or its licensors')
own work. They are **not** covered by RustCord's licence and no licence to them
is granted here:

- `apps/rustcord/fonts/discord-icons.ttf` and `fonts/discord-icons-src/discord_icons.json`:
  Discord's interface icons (SVG paths read from its web client).
- `apps/rustcord/assets/add-server/`, `assets/boosts/`, `assets/group-dm/`,
  `assets/server-tag/`, and `assets/connections/add/` and `tile/`: Discord's artwork and its
  platform icons (the logos are trademarks of their owners).
- `apps/rustcord/assets/call/`, `keyboard-combos/`, `sensitive/` and `standing/`: Discord's
  interface icons and artwork.

RustCord's own logo (`apps/rustcord/assets/rustcord.*`, `icon-256.png`) is under RustCord's
licence. Emoji images and Discord's notification sounds are not in the repository: they are
loaded from jsDelivr and discord.com when needed. Neither are the fonts gg sans (Discord),
Ginto Nord (Dinamo) and Pricedown (Typodermic): RustCord downloads the files Discord's web
client uses from discord.com when it first starts, and keeps them on the user's PC
(`apps/rustcord/src/discord_fonts.rs`, which unpacks them with
[wuff](https://github.com/nicoburns/wuff), MIT).

## Fonts under the SIL Open Font License

`apps/rustcord/fonts/hanken-grotesk/` is RustCord's built-in font: Hanken Grotesk 3.013,
Copyright 2021 The Hanken Grotesk Project Authors (https://github.com/marcologous/hanken-grotesk),
scaled and spaced for RustCord by the `build.py` beside it.

`apps/rustcord/fonts/dns/` holds the display-name fonts, renamed builds made for Discord:

| File | Copyright |
| --- | --- |
| `dns3-Sakura.ttf` | Copyright 2019 The Cherry Bomb Project Authors (https://github.com/satsuyako/CherryBomb) Portions Copyright 2025 Discord Inc. |
| `dns4-Jellybean.ttf` | Copyright (c) 2007 Angel Koziupa (sudtipos@sudtipos.com), Copyright (c) 2007 Alejandro Paul (sudtipos@sudtipos.com), with Reserved Font Name "Chicle" Portions Copyright 2025 Discord Inc. |
| `dns6-Modern.otf` | Copyright 2020 The MuseoModerno Project Authors (https://github.com/Omnibus-Type/MuseoModerno) Portions Copyright 2025 Discord Inc. |
| `dns7-Medieval.otf` | Copyright 2023 Max Lillo Portions Copyright 2025 Discord Inc. |
| `dns8-8Bit.ttf` | Copyright 2021 The Pixelify Sans Project Authors (https://github.com/eifetx/Pixelify-Sans) Portions Copyright 2025 Discord Inc. |
| `dns10-Vampyre.ttf` | © 2023, Jules Durand & Collletttivo Portions Copyright 2025 Discord Inc. |
| `dns12-Tempo.ttf` | Copyright 2017, The Mozilla Foundation Portions Copyright 2025 Discord Inc. |
| `dns13-MonkeyBars.ttf` | Copyright 2023 The Playpen Sans Project Authors (https://github.com/TypeTogether/Playpen-Sans) Portions Copyright 2025 Discord Inc. |
| `dns14-Mainframe.ttf` | Copyright 2018 The Orbitron Project Authors (https://github.com/theleagueof/orbitron), with Reserved Font Name: "Orbitron". Portions Copyright 2025 Discord Inc. |
| `dns15-Headbang.ttf` | Copyright (c) 2012, Pablo Impallari (www.impallari.com/impallari@gmail.com), Copyright (c) 2012, Brenda Gallo (gbrenda1987@gmail.com), Copyright (c) 2012, Rodrigo Fuenzalida (www.rfuenzalida.com/hello@rfuenzalida.com), with Reserved Font Name 'New Rocker' Portions Copyright 2025 Discord Inc. |
| `dns16-Journal.ttf` | Copyright (c) 2014 Indian Type Foundry (info@indiantypefoundry.com) Portions Copyright 2025 Discord Inc. |

All of them are under this licence:

```
-----------------------------------------------------------
SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007
-----------------------------------------------------------

PREAMBLE
The goals of the Open Font License (OFL) are to stimulate worldwide
development of collaborative font projects, to support the font creation
efforts of academic and linguistic communities, and to provide a free and
open framework in which fonts may be shared and improved in partnership
with others.

The OFL allows the licensed fonts to be used, studied, modified and
redistributed freely as long as they are not sold by themselves. The
fonts, including any derivative works, can be bundled, embedded, 
redistributed and/or sold with any software provided that any reserved
names are not used by derivative works. The fonts and derivatives,
however, cannot be released under any other type of license. The
requirement for fonts to remain under this license does not apply
to any document created using the fonts or their derivatives.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this license and clearly marked as such. This may
include source files, build scripts and documentation.

"Reserved Font Name" refers to any names specified as such after the
copyright statement(s).

"Original Version" refers to the collection of Font Software components as
distributed by the Copyright Holder(s).

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to a
new environment.

"Author" refers to any designer, engineer, programmer, technical
writer or other person who contributed to the Font Software.

PERMISSION & CONDITIONS
Permission is hereby granted, free of charge, to any person obtaining
a copy of the Font Software, to use, study, copy, merge, embed, modify,
redistribute, and sell modified and unmodified copies of the Font
Software, subject to the following conditions:

1) Neither the Font Software nor any of its individual components,
in Original or Modified Versions, may be sold by itself.

2) Original or Modified Versions of the Font Software may be bundled,
redistributed and/or sold with any software, provided that each copy
contains the above copyright notice and this license. These can be
included either as stand-alone text files, human-readable headers or
in the appropriate machine-readable metadata fields within text or
binary files as long as those fields can be easily viewed by the user.

3) No Modified Version of the Font Software may use the Reserved Font
Name(s) unless explicit written permission is granted by the corresponding
Copyright Holder. This restriction only applies to the primary font name as
presented to the users.

4) The name(s) of the Copyright Holder(s) or the Author(s) of the Font
Software shall not be used to promote, endorse or advertise any
Modified Version, except to acknowledge the contribution(s) of the
Copyright Holder(s) and the Author(s) or with their explicit written
permission.

5) The Font Software, modified or unmodified, in part or in whole,
must be distributed entirely under this license, and must not be
distributed under any other license. The requirement for fonts to
remain under this license does not apply to any document created
using the Font Software.

TERMINATION
This license becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT
OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM
OTHER DEALINGS IN THE FONT SOFTWARE.
```
