<div align="center">

<img src="packaging/windows/discord.ico" width="128" alt="Discord Obsidian's icon">

# Discord Obsidian

**A lightweight, native Discord client, written in Rust.**<br>
No Electron, no browser engine: one small program that looks and feels like Discord.

<a href="#downloads">📦 Downloads</a> •
<a href="#highlights">⚡ Highlights</a> •
<a href="#quick-start">🛠️ Quick Start</a> •
<a href="#features">📋 Features</a> •
<a href="#rencord">🧩 Rencord</a> •
<a href="#architecture">🏗️ Architecture</a> •
<a href="#faq">❓ FAQ</a>

![Rust](https://img.shields.io/badge/rust-1.98%2B-dea584?logo=rust)
![UI](https://img.shields.io/badge/ui-egui%20%2F%20Direct3D%20%26%20OpenGL-e67e22)
[![License](https://img.shields.io/badge/license-PolyForm%20Noncommercial-ed4245)](LICENSE)

<img src="docs/screenshots/chat.png" width="900" alt="Discord Obsidian showing a server's chat, channel list and member list">

</div>

> [!WARNING]
> Discord Obsidian is unofficial and not made or endorsed by Discord. Third-party clients are
> against Discord's Terms of Service and could get your account flagged. Use it at your own risk.

Discord Obsidian is built on [RustCord](https://github.com/VRonGitHub/RustCord), with what
Discord Obsidian had before it: calls that get through the UAE's voice blocking, screen sharing
at up to 360 fps, and its installer and updates.

<a id="downloads"></a>
## 📦 Downloads

Everything is on the [Releases](https://github.com/yksaionara/discord-obsidian/releases) page.

**Windows:** run **`Discord-Setup.exe`**. Windows 10 or 11; no administrator rights needed. It
installs to `%LOCALAPPDATA%\Programs\Discord Obsidian`.

- The installer isn't code-signed, so SmartScreen may warn the first time: **More info → Run anyway**.
- Discord Obsidian updates itself: a minute after it starts, and every 5 minutes after that, it looks
  for a newer release here, downloads `Discord-Setup.exe` and checks it against the SHA-256 GitHub
  lists for it. A green button at the top of the server list fills as it downloads; then a card
  says **Update Ready!** (in a call too), and its Restart, the green button or the next start
  installs it. Settings → About turns this off.
- **Coming from the earlier Discord Obsidian (0.5.x):** nothing to do. It updates itself to this
  one within a minute, into the same folder and shortcuts, and stays logged in: the first start
  takes over the login the earlier version kept in Windows' Credential Manager. Its settings
  don't carry over.

**Linux and macOS (experimental):** build from source (see [Quick Start](#quick-start)). Go Live
screen sharing and the camera are Windows-only.

**Calls in the UAE:** a call's and a stream's connection open with two one-byte packets before
Discord's own, as Discord Drover's direct mode does, which gets them past networks that block
Discord's voice by its first packet. A `drover-packet.bin` beside `Discord Obsidian.exe` goes
out first, for networks those two don't fool; `OBSIDIAN_NO_VOICE_PREAMBLE` set to anything turns
it all off.

**360 fps screen sharing:** the share window is laid out as Discord's (Applications, Entire Screen,
Devices, and the gear's menu). It offers 15, 30 and 60 fps, as Discord does, then 120, 144, 240
and 360, and every resolution, with or without Nitro. Shares are captured the ways Discord's
client captures them, in its order: Windows Graphics Capture, then DXGI Desktop Duplication
(whole screens only), then GDI (at most 30 fps). A way Windows refuses gives way to the next
(`crates/voice/src/screen/ways.rs`). Windows Graphics Capture of a screen can go quiet when a
game in full screen takes the display over; Desktop Duplication then takes its place until that
game leaves the front, except while VALORANT is open, whose window seems to hide itself from
every capture some minutes after Desktop Duplication starts beside it. A shared window that
fills its screen in front, as a game being played does, is captured as that screen; otherwise
it's captured as a window, so windows in front don't show. A game that hides its window from
capture can't be shown: sharing it stops with the reason. A game shared while minimized is sent
at its screen's size and appears once it's back in front.
The pictures stay on the graphics card on their way to NVIDIA's encoder: a shader scales and
converts each one there, and only your own preview, or an encoder that can't take them, copies
one to memory. The capture asks Direct3D for the highest GPU priority, so a game using the
whole GPU doesn't hold it back.
A stream's bitrate is estimated the way Discord's client estimates it (libwebrtc's GoogCC,
with the settings its own log shows; `crates/voice/src/bwe.rs`). Every video packet carries
Discord's header extensions (send time, a transport-wide sequence number, and that it's a
screen share), and Discord's server reports when each arrived. The share starts at
600 kbit/s, probes with short bursts at 2.1 and 4.2 Mbit/s (and higher while they succeed;
each packet of a burst resends the latest video packet, as Discord's client's do), and then
follows the delay: when packets start arriving later than they were sent
it backs off to 0.85 of what got through, before anything is lost. Loss over 10% halves the
fraction lost off it, as before. It stays between 500 kbit/s (padding fills up to that while
the picture is calm, so the server keeps reporting) and Discord's own ceiling (9 Mbit/s above
720p or 30 fps, 3.5 Mbit/s otherwise), and never above the most Discord's server says it
takes for the share (its REMB). A server that sends no arrival reports leaves loss
alone in charge, climbing 1.5x a second until the first loss. A camera in a call is
estimated the same way, from 150 kbit/s and without padding to a minimum.
The frame rate picked is the one sent, at every resolution: the bitrate is shared among that
many pictures, so 240 fps of 1080p is softer in motion than 60 at the same 9 Mbit/s, and a
smaller resolution makes it sharper. Lost packets are resent; a
viewer's request for a keyframe, or a packet lost since the last keyframe that can't be resent,
gets at most one keyframe a second. A picture that stops changing is sent again ten times a
second for two seconds, then twice a second, each time sharper, so small text becomes readable.
On an NVIDIA graphics card the stream is encoded the way Discord's client encodes it: NVIDIA's
encoder is called directly (not through Media Foundation), H.264 at preset P4 with low-latency
tuning and a constant bitrate, and a rate-control buffer of a quarter second of the bitrate,
renewed with each bitrate change, so a busy picture takes the bits it needs and motion stays
sharp. On an RTX 40 or later the share also offers AV1, first, as Discord's client does, and
Discord's server picks it while everyone watching can decode it (switching to H.264 when
someone who can't joins, and back): AV1 at preset P6 with high-quality tuning and two passes,
Discord's own setup, up to 60 fps, and P4 with low-latency tuning above. The pictures
behind a big one wait in a send queue of half a second instead of being skipped.
Watching takes AV1, H.265 and H.264, in Discord's order; AV1 and H.265 only where the graphics
card decodes them and Windows has its video extension for them (H.264 always). A stream that's
connected but shows no picture is asked for again after 8 s, up to three times.
When sharing, other graphics cards, or an NVIDIA driver older than 522, use the GPU encoder
through Media Foundation, whose rate-control buffer holds four frames: it overshoots a larger
one. Either way packets leave at no more than one and a half times the target. The GPU encoder
spends its bitrate per picture, so when the screen or game delivers fewer pictures than the
share's frame rate (a 240 fps share of a 144 Hz screen) it's given more, up to three times (in AV1 down to 60 pictures a second),
to send what the stream aims for. A viewer joining or leaving keeps the encoder running.

<a id="highlights"></a>
## ⚡ Highlights

- 🪶 **Light:** one native process, idling around 50 MB of RAM in the background on Windows and well under 1% CPU.
- 🚀 **Fast:** your servers are on screen about a third of a second after you start it.
- 🎨 **Looks like Discord:** Discord's layout, icons, font, colours, Nitro gradient themes and menus, rebuilt natively.
- 🎙️ **Voice, video and Go Live:** calls with noise suppression and echo cancellation, camera, screen sharing up to 360 fps, soundboard.
- 🧩 **Rencord:** a built-in mod system with ports of popular Vencord plugins, plus Vencord/BetterDiscord themes.
- 🔒 **Private:** no telemetry, no tracking calls, your token stays in your system's credential store.
- 🖥️ **Windows, Linux and macOS:** a Windows installer, and experimental Linux and macOS builds.

<a id="showcase"></a>
## ✨ Showcase

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/themes.png" alt="The same chat in four Nitro colour themes"><br><sub><b>Every Nitro colour theme</b>: Chroma Glow, Neon Nights, Hexagon, Sunset and more</sub></td>
    <td width="50%"><img src="docs/screenshots/process-viewer.png" alt="The Process Viewer"><br><sub><b>Process Viewer:</b> see exactly what Discord Obsidian uses</sub></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/emoji-picker.png" alt="The emoji picker"><br><sub><b>Emoji, GIF and sticker pickers</b> with search and favourites</sub></td>
    <td>
      <img src="docs/screenshots/profile.png" width="48%" alt="A profile card">
      <img src="docs/screenshots/message-menu.png" width="40%" alt="The message menu"><br>
      <sub><b>Profile cards and message menus</b> laid out like Discord's</sub>
    </td>
  </tr>
</table>

<sub>Screenshots are from demo mode (`--demo`), which runs with simulated servers and no account.</sub>

<a id="benchmarks"></a>
## 📊 Benchmarks

Measured with Discord Obsidian 0.4.36 (release build) on Windows 11, logged in to a real account:

| | Discord Obsidian |
| --- | --- |
| Processes | **1** (plus WebView2 only while you log in) |
| RAM, idle in the background | **~50 MB** working set, ~250 MB private |
| RAM, idle on Linux (0.4.54, measured by a user) | ~105 MB of its own, ~245 MB resident with the libraries it maps |
| CPU, idle | **0.2–1 %** of one core |
| Account on screen after start | **~0.35 s** |
| Installer download | **~18 MB** |

What 0.4.59 changed, measured in demo mode with 130 servers and messages arriving all the time
(Windows 11, i5-8400, GTX 1060; CPU in percent of one core, memory as reserved):

| | 0.4.58 | 0.4.59 |
| --- | --: | --: |
| Looking at a busy chat | 10.0 %, 223 MB | **2.5 %, 177 MB** |
| Scrolling the chat | 20.9 % | **12.2 %** |
| GIFs playing | 8.9 % | **2.7 %** |
| Watching a 1080p stream at 60 fps | 60 %, 264 MB | **7.5 %, 182 MB** |
| Playing a 1080p video at 60 fps | 184 %, 359 MB | **18.5 %, 340 MB** |

The official app and Electron-based clients run a full Chromium browser with several processes.
Compare them yourself in Task Manager, or open Discord Obsidian's **Settings → Process Viewer**, which
shows what Discord Obsidian uses, live.

<a id="quick-start"></a>
## 🛠️ Quick Start (build from source)

Discord Obsidian builds on Windows with Rust 1.98 or newer and the MSVC toolchain (Rust's default there).

**1. Install the tools** (once), in PowerShell:

```powershell
winget install -e --id Rustlang.Rustup
winget install -e --id Git.Git
winget install -e --id Kitware.CMake
winget install -e --id LLVM.LLVM
winget install -e --id NASM.NASM
winget install -e --id Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

- [Rust](https://rustup.rs). Already have it? Run `rustup update`.
- [Git](https://git-scm.com), to get the code.
- [CMake](https://cmake.org), which builds Opus, the voice codec, and BoringSSL. The copy that
  comes with the Build Tools isn't enough: the build only finds the one in a full Visual Studio.
- [LLVM](https://llvm.org) and [NASM](https://nasm.us), for BoringSSL: the TLS library that
  RustCord's connection to Discord is made with, so that it looks like the browser it names. LLVM
  gives its Rust bindings (libclang), NASM its assembly.
- The [Visual Studio C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
  with the "Desktop development with C++" workload: Rust links with them, and they compile Opus
  and OpenH264. Visual Studio with that workload works too.

NASM's installer doesn't add it to PATH, so add it (it installs for your user, in
`%LOCALAPPDATA%\bin\NASM`; older versions in `%ProgramFiles%\NASM`):

```powershell
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$env:LOCALAPPDATA\bin\NASM", "User")
```

Then open a new terminal, so it finds them. `cargo --version`, `cmake --version` and
`nasm -v` should all answer. NASM also gives OpenH264, the software video codec for Go Live and
cameras, its fast assembly.

**2. Get the code and run it:**

```powershell
git clone https://github.com/yksaionara/discord-obsidian.git
cd discord-obsidian
cargo run --release -- --demo   # demo with simulated servers, no account needed
cargo run --release             # log in with your Discord account
```

The first build compiles about 490 crates: 7 minutes on a 6-core Intel i5-8400, and about 2 GB
in `target`. Later ones only rebuild what changed. The program ends up in
`target\release\rustcord.exe`, which you can run directly from then on.

**3. Optional: build the installer.** With [Inno Setup](https://jrsoftware.org/isinfo.php)
installed, `ISCC.exe /DAppVersion=<version> /DSrc=..\..\target\release packaging\windows\Discord-Setup.iss`
writes `dist\Discord-Setup.exe`. `.github/workflows/windows.yml` does the same on GitHub's
machines on every push, and keeps the installer as the run's artifact.

<details>
<summary><b>Building on Linux</b></summary>

Install Rust with [rustup](https://rustup.rs) (distributions' own Rust packages are often older
than 1.98), Git and the development libraries:

```sh
# Ubuntu 22.04+ / Debian 12+
sudo apt install build-essential pkg-config cmake nasm clang libclang-dev libwebkit2gtk-4.1-dev libgtk-3-dev \
  libasound2-dev libdbus-1-dev libxdo-dev
# Fedora
sudo dnf install gcc gcc-c++ pkgconf-pkg-config cmake nasm clang-devel webkit2gtk4.1-devel gtk3-devel \
  alsa-lib-devel dbus-devel libxdo-devel
# Arch
sudo pacman -S --needed base-devel cmake nasm clang webkit2gtk-4.1 gtk3 alsa-lib dbus xdotool
```

Then build it, and pack it if you like:

```sh
cargo run --release -- --demo         # try it straight away
cargo build --release                 # the program: target/release/rustcord
sh packaging/linux/package.sh         # dist/Discord Obsidian-<version>-linux-x86_64.tar.gz
```

`.github/workflows/linux.yml` is the exact recipe GitHub uses for the releases, on Ubuntu 22.04.

</details>

<details>
<summary><b>Building on macOS</b></summary>

Install Rust with [rustup](https://rustup.rs), Git and the Xcode Command Line Tools
(`xcode-select --install`), plus CMake (`brew install cmake`; on an Intel Mac optionally
`brew install nasm` too, for OpenH264's fast assembly), then build it:

```sh
cargo run --release -- --demo         # try it straight away
cargo build --release                 # the program: target/release/rustcord
```

`packaging/macos/package.sh` turns an Apple Silicon and an Intel build into
`dist/RustCord-<version>-macos-universal.dmg`; `.github/workflows/macos.yml` is the exact recipe
GitHub uses for the releases, and starts the app on a Mac to check it.

</details>

<details>
<summary><b>Good to know</b></summary>

- `cargo test --workspace` runs more than 800 unit tests.
- The Windows installer is `packaging/windows/Discord-Setup.iss`, made with Inno Setup (Quick Start, step 3).
- A build from source has no Discord Obsidian badge registry unless you give it one: set
  `RUSTCORD_REGISTRY_URL` to its address before building (`server/README.md` explains how to run
  your own). Everything else works the same.
- Debug builds (`cargo run` without `--release`) work but are slower, and they enable the
  developer switches (`RUSTCORD_DEV_*`, `RUSTCORD_DUMP_*`); release builds compile those out
  unless you pass `--features dev-hooks`.

</details>

<a id="build-problems"></a>
<details>
<summary><b>If the build fails</b></summary>

- **"is `cmake` not installed?"**: CMake is missing, or the terminal was open before it was
  installed. Install it (step 1) and open a new terminal.
- **"linker `link.exe` not found"**: the Build Tools are missing the "Desktop development with
  C++" workload. Add it in the Visual Studio Installer (**Modify**).
- **A package "requires rustc 1.98"** (or newer): your Rust is older. Run `rustup update`.
- **btls-sys: "Unable to find libclang"** or **"No CMAKE_ASM_NASM_COMPILER could be found"**:
  LLVM or NASM is missing (step 1), or the terminal was open before they were installed. On
  Windows, NASM must be on PATH (step 1's last line); `LIBCLANG_PATH` can point at LLVM's `bin`
  folder if it lives somewhere else.
- **Windows, with a `-gnu` toolchain** (`rustup show` lists `x86_64-pc-windows-gnu`): Discord Obsidian is
  built with MSVC. `rustup default stable-msvc` switches to it.
- **Linux, "The system library `…` required by crate `…` was not found"**: one of the development
  libraries above is missing; the message names it (`webkit2gtk-4.1`, `gtk+-3.0`, `alsa`…).
- **NASM installed after a first build**: OpenH264 isn't rebuilt by itself. Run
  `cargo clean --release -p openh264-sys2` once.
- **Out of disk space**: the build fills `target` (about 2 GB for a release build; debug builds and tests add their own). `cargo clean`
  empties it.

Still stuck? [Report it](https://github.com/yksaionara/discord-obsidian/issues/new?template=bug_report.yml)
(area "Building from source") with the end of the build's output.

</details>

<a id="features"></a>
## 📋 Features

<details open>
<summary><b>💬 Chat</b></summary>

- Live messages with resume and reconnect; history loads as you scroll up and keeps your place
- Sending, replies (with a ping toggle), editing (↑ edits your last message), deleting, typing indicators
- Discord markdown: bold, italics, underline, strike, spoilers, quotes, lists, headings, subtext,
  masked links, mentions, custom emoji, `<t:…>` timestamps, and code blocks highlighted in
  Discord's colours (Rust, JS/TS, Python, the C family, Lua, shell, SQL, JSON/YAML/TOML, CSS, diff, HTML)
- Images, files, embeds, stickers, forwarded messages, polls, and an audio player for attachments;
  Spotify links drawn as Spotify's player, which only loads when you press play
- Emoji (Twemoji, jumbo emoji), reactions, and emoji, GIF and sticker pickers, the emoji and sticker
  ones also with the arrow keys; `/gif` and `/sticker` search from the message box
- Uploads by button, drag and drop or paste (screenshots, copied pictures and files); pasted text
  too long for one message goes as message.txt
- Discord's message menu and hover toolbar (hold Shift for its extra buttons and a Delete that
  doesn't ask), the red NEW line and the "new messages since…" bar
- Messages and profiles reported to Discord, with Discord's own form
- Hebrew, Arabic and other right-to-left messages read from right to left, also while you write them
- Inbox (Ctrl + I): Unreads, Mentions, Bookmarks, Reminders and Scheduled messages
- Videos play in the chat; Discord's media viewer, text-file previews and sensitive-media filters
- Search with Discord's Filters window, sort, history and DM search; keyboard navigation of
  messages (Tab in the message box) and Discord's shortcuts (Ctrl + / lists them)
- The star on any picture, GIF or video in a message keeps it in your favourite GIFs
- Forum channels, with how many of their posts are new, threads and the Threads list. A forum's
  open posts fold away under it
- Slash commands as in Discord: each app's commands as you type `/`, options as pills with member,
  role and channel pickers, a bot's own suggestions, and Discord's checks before sending

</details>

<details>
<summary><b>🏠 Servers, DMs and friends</b></summary>

- Servers with folders, categories and per-channel permission checks, so hidden channels stay hidden
- Favorites, Stage channels, Discover, Events, Server and Channel Settings (with Discord's Server
  Profile page: traits, games and the server's card as it will look), Mod View, onboarding,
  membership applications, and apps: the App Directory and apps' commands in message and user menus
- Several accounts: Switch Accounts in the account menu
- DMs and group DMs, unread state and mention badges synced with Discord
- Friends page (online, all, pending, blocked), quick switcher, invites, muting and notification levels
- Remembers where you were in every server and chat, also after a restart
- Desktop notifications (on Windows you can answer, react or mark as read right in them), and a
  tray icon: closing the window leaves Discord Obsidian running there, as in
  Discord (System → General → Minimize Discord Obsidian to System Tray). In a call it turns into
  Discord's circle: grey, green while you talk, red while you're muted or deafened
- Opens on the monitor, at the place and size it was closed at (Windows)

</details>

<details>
<summary><b>🎙️ Voice and video</b></summary>

- Voice channels and calls: mute, deafen, devices, volumes, ping stats and automatic rejoin (first
  in place, so streams go on). The
  microphone goes out as Discord's own client sends it: WebRTC's echo cancellation (AEC3) and
  automatic gain control (AGC2) around Voice Isolation's noise suppression (DPDFNet,
  where Discord uses Krisp), which also keeps typing and breathing out and leaves a clear voice as it is, a speech detector
  (RNNoise's) for "Automatically determine input sensitivity" (on, as in Discord), and mono
  Opus with forward error correction
- Per-person volume (0–200 %) and local mute, plus server mute, deafen and disconnect with permissions
- Drag someone in voice onto another voice channel to move them there (Move Members), or yourself to switch
- Camera video in calls
- Go Live: share a screen or window at 720p, 1080p, 1440p or source quality, 15–360 fps, with audio
  (Windows 10 version 2004 or newer; a shared window brings only its own app's sound); watch other people's streams, up to four at once, each
  playing in its tile, or one on the stage with the call in one row under it (click a stream
  there to bring it up; the row hides with its button). A stream's tile has the stream's own
  menu, and your own preview pauses while the window isn't focused, as in Discord. Click
- Emoji reactions in calls, Ring and Stop Ringing for single people, and a question before you
  switch calls (which can be turned off)
  your own share's tile to put it on the stage, and double-click it there for full screen
- While you stream, the share button opens Discord's stream menu: Stop Streaming, Change Stream
  (another screen or window without ending the stream), Stream Quality and Share Stream Audio.
  The quality you last picked is what the next stream starts with
- A watched stream shows Discord's bar on hover, with Mute Stream and Full Screen at its bottom
  right (or double-click it); its menu has Mute Stream too. The wheel zooms in up to 8× toward
  the pointer, and dragging looks around
- Leave the call's view while watching and the stream keeps playing in a small popout you can
  move; click it to go back to the call
- Pop a server call out into a window of its own, as in Discord's desktop app: streams keep
  playing there while the main window is minimized or in the tray
- Join, mute and the other sounds play on the output device chosen in Voice & Video, and return to
  it when a headset reconnects
- Soundboard: every server's sounds and Discord's, and you hear the ones others play
- On Windows: Push to Talk and Push to Mute (with Discord's sounds), and Toggle Mute / Toggle
  Deafen / Toggle Screen Share / Toggle Streamer Mode keybinds that work in any app, also on
  Mouse 4, Mouse 5 or the middle button, and with two keys together. Push to Talk can keep the
  microphone open for a moment after you let go
- A game overlay like Discord's desktop app's: voice, chat, notifications and quick actions over
  your game, in see-through windows of Discord Obsidian's own, nothing added to the game (Windows; new on
  Linux and macOS)
- End-to-end encrypted calls (Discord's DAVE protocol). Discord Obsidian asks before it shows a stream that isn't

</details>

<details>
<summary><b>👤 Profiles and presence</b></summary>

- Profile cards and full profiles: banners, badges, pronouns, bios, roles, mutual friends and servers, connections
- The Discord Obsidian badge among Discord's on the profiles of people who use it too, with a green
  dot while they're on it right now (the registry's last hello is recent, they haven't quit, and
  Discord shows them online, not Invisible); its hover card says since when
- Names in role colours (gradient and holographic ones too), role icons, server tags, avatar
  decorations, nameplates
- Statuses, custom statuses and activities; set your own from the account menu
- Your activity as in Discord's desktop app: the game you're playing (found among the running
  programs with Discord's list of detectable games: by program name and, where the list asks,
  command line, or for a game the list knows only by its store, by its Steam, Epic, Ubisoft
  Connect or Microsoft Store install; or added in Registered Games), and Rich Presence from
  games that support Discord's RPC, checked and sent as Discord's client does (osu!'s beatmap,
  rank and mode, a lobby's size and who may join it)
- Registered Games notes when and how long you played, on your PC, and shows it under Recent
  Activity on your own profile. Others see your games there only if you also turn on Add my games
  to Recent Activity, which tells Discord (off by default)
- Activity cards as Discord draws them: a game's party ("In a lobby (2 of 16)"), the green
  time it has been going, a game's buttons ("View beatmap"), and its links
- Spotify: see what friends are playing, a Spotify controller and Listen Along
- SoundCloud: the song a SoundCloud tab plays shows as your activity, with its cover and a
  Listen on SoundCloud button, like Spotify's (Windows, Linux and macOS; Settings → Activity
  Privacy)
- Streamer Mode as in Discord: names cut to their first letter, personal information hidden,
  and on by itself while OBS, XSplit and the like run
- Quests, from accepting one to its reward: videos (on Windows and Linux), codes, Orbs and
  decorations. Quests to play or stream a game only count in Discord's desktop app
- Profile editor for your main and server profiles (Settings → Profiles); Settings → Account →
  Account Standing; Settings → Nitro

</details>

<details>
<summary><b>🎨 Look and feel</b></summary>

- Discord's Light, Ash, Dark and Onyx themes, your account's Nitro client theme, every Nitro
  gradient preset, and RGB, whose colours go round the hue wheel
- UI Themes (Settings → Appearance): Classic, Discord's look; macOS, with a see-through window
  (Windows 11), a Dock-like server list and rounder controls; or Horizontal, with the server list
  along the top, so the channels and chat get the full width
- App Icon (Settings → Appearance): five icons for the window, the tray, the taskbar or Dock, and
  Discord Obsidian's shortcuts
- Discord's font (gg sans, downloaded from Discord at the first start), icons and layout sizes, including a resizable sidebar
- Discord Obsidian's menus and settings in all 32 of Discord's languages, following your account's
  language (Settings → Language & Time)
- Vencord and BetterDiscord themes, a themes folder and wallpapers through [Rencord](#rencord)
- High Performance Mode (Settings → Process Viewer) stops animations and moving pictures, for
  slower PCs

</details>

Not yet: Activities (Discord's apps played together in a call).

<a id="rencord"></a>
## 🧩 Rencord

Rencord is Discord Obsidian's own client-mod system, inspired by Vencord. Vencord plugins patch Discord's
web code, which Discord Obsidian doesn't have, so they can't run as they are. Rencord gives plugins
native hooks at the same points instead, and popular plugins are ported to them by hand.

| Plugin | Vencord equivalent | What it does |
| --- | --- | --- |
| MessageLogger | MessageLogger | Keeps deleted messages (red text or overlay) and shows edit history. Ignore lists for users, channels and servers. |
| ClearURLs | ClearURLs | Strips tracking parameters (`utm_*`, `fbclid`, `si`, Amazon `/ref=`, …) from links before they're sent. Custom rules supported. |
| MessageSelect | (none) | Hold Ctrl + Shift and click messages to check them off, then Ctrl + C copies them all; Esc clears. |
| SilentTyping | SilentTyping | Others don't see "is typing…" from you. |
| NoReplyMention | NoReplyMention | Replies start with "@" off, so they don't ping the author unless you turn it on. Ignore list for channels. |
| TextReplace | TextReplace | Your own `find => replace` rules, run on your messages before they're sent (and edits, if you like). |
| SendTimestamps | SendTimestamps | Write `HH:MM` in a message and it becomes a live Discord timestamp for today, or tomorrow if the time has passed. |
| MicSoundboard | (none) | Where Discord's soundboard can't be used, sounds play through your mic. Also plays another application's live audio through your mic (Windows and Linux), with its own volume. |
| MemberCount | MemberCount | How many people a server has, and how many are online, in its server-list tooltip and at the top of the member list. |
| PlatformIndicators | PlatformIndicators | Which devices people are on (desktop, mobile, web or console), beside their names in the member list, DMs and chat. |
| AnonymiseFileNames | AnonymiseFileNames | Files you upload get a new name (random letters, one you choose, or the time), keeping the extension and spoiler mark. A button on each attachment renames it or keeps its name. |
| Unindent | Unindent | Code blocks you send or edit lose the indentation every line shares. |
| ReverseImageSearch | ReverseImageSearch | "Reverse Image Search" in a picture's message menu opens it in Google Lens, Yandex, TinEye, Bing, SauceNAO or IQDB. |
| FakeMessage | FakeMessage | Fake messages, call logs and incoming-call screens drawn only on this PC: ghost/phone/incoming buttons in the message box, `/fakemessage` and `/fakecall`, and a right-click Fake Message on people. Nothing is sent to Discord. |
| Translate | Translate | "Translate" on a message's hover bar or menu shows its text in your language, in place of the original and marked as translated, or under it (a setting). It is translated on your PC with Firefox's offline models: no message goes to a translation service. Each language is downloaded once (about 25 MB). A setting picks MyMemory and Google Translate instead, which know more slang; the texts you translate are then sent to them. |
| SilentMessageToggle | SilentMessageToggle | A bell in the message box sends your messages silently, like `@silent`. |
| ReadAllNotificationsButton | ReadAllNotificationsButton | "Read All" under Home marks every server as read. |
| ShowMeYourName | ShowMeYourName | Usernames beside (or instead of) nicknames in chat. |
| TypingIndicator | TypingIndicator | Dots after a channel's name while someone types in it; who, in the tooltip. |
| TypingTweaks | TypingTweaks | Avatars and role colours in the “… is typing…” line above the message box, and who is typing when several people are. |
| CallTimer | CallTimer | "Connected for 1:02:03" in the Voice Connected panel. |
| Dock | (none) | The server list magnifies under the pointer like macOS's Dock, in any UI theme (the macOS UI theme has it on already). |
| WhosWatching | WhosWatching (Equicord) | Who's watching your stream: hover your own row in the voice channel, or see their faces under the Voice Connected panel. |
| VolumeBooster | VolumeBooster (Equicord) | User Volume and Stream Volume go past 200%, to 200% times its multiplier (1 to 5, so up to 1000%). |
| AlwaysTrust | AlwaysTrust | Links to other sites open without the "Leaving Discord Obsidian" prompt. Off unless you switch it on. |
| NoBlockedMessages | NoBlockedMessages | Messages from people you've blocked (and, if you like, ignored) aren't shown, and don't count as missed. |
| BetterNsfwTag | (none) | An NSFW badge after the name of age-restricted channels. |
| GameActivityToggle | GameActivityToggle | A button beside Mute and Deafen that turns "Share my activity" on and off. |
| BetterFolders | BetterFolders | An open folder's servers get a column of their own beside the server list, plus rules for when folders open and close. |
| NoPendingCount | NoPendingCount | No count badges for incoming friend requests and message requests (each can be kept). |
| BetterGifPicker | BetterGifPicker | The GIF picker opens on your favourite GIFs instead of the trending page. |
| ShowHiddenChannels | ShowHiddenChannels | Channels you can't see stay in the channel list with a lock; opening one shows a lock screen. Only what Discord already sent is used, nothing is fetched. |
| FakeNitro | FakeNitro | Server emoji and stickers you can't use go out as links to their pictures (animated stickers as a GIF made on your PC; Lottie ones can't be faked), and such links are drawn as the real thing. Every Go Live resolution and frame rate can be picked; Discord still sets the bitrate. Others see links. |
| CompressToFit | (none) | A file over your upload limit (10 MB without Nitro, more with Nitro or in a boosted server) is compressed on your PC to fit before it is sent, with a Cancel button: still pictures become JPEGs (transparent parts turn white) and, on Windows, videos become MP4s through Windows' own codecs. The file on disk stays as it is. |
| OpenInApp | OpenInApp | Spotify, Steam and TIDAL links open in their apps when those are installed, each with its own switch. A middle click still opens the browser. |
| StaffTag | (none) | A crown beside the names of a server's owner, administrators and moderators, and of a thread's or group's owner, in their role's colour; which, in the tooltip. |
| ServerDetails | (none) | A server's owner, age, when you joined, its channels, roles, boosts and language in its server-list tooltip. Only what Discord already sent is used. |
| ViewProfilePicture | (none) | Buttons in a profile's banner open the avatar and the banner at full size. |
| USRBG | USRBG | Custom profile banners from the USRBG database for anyone, without Nitro, on profiles and in voice calls (off by default; asks usrbg.is-hardly.online for its public banner list while enabled). |
| CharacterCounter | CharacterCounter | Your message's length and Discord's limit (2,000, or 4,000 with Nitro) above the message box, coloured as you get close. |
| CopyFileContents | CopyFileContents | A button on text file previews copies the file's contents (the first 50 KB of a bigger one). |
| FriendsSince | FriendsSince | When you became friends, in a friend's small profile and beside their DM too. |
| ImageFilename | ImageFilename | A picture's file name (or its whole address) when you hover over it. |
| RelationshipNotifier | RelationshipNotifier | A notice when a friend, a friend request, a group or a server is gone, also for what went while RustCord was closed. The list it compares with stays on your PC, beside RustCord's other cached account data. |
| ReplyTimestamp | ReplyTimestamp | When the message someone replied to was sent, in the line above the reply. |
| ServerListIndicators | ServerListIndicators | How many friends are online, or how many servers you're in, under Home. |
| ShowTimeoutDuration | ShowTimeoutDuration | A clock beside the name of someone in a timeout, with how long it still lasts. |
| VoiceChatDoubleClick | VoiceChatDoubleClick | Voice channels in the channel list are joined with a double click, so a stray click doesn't connect you. |
| CopyUserURLs | CopyUserURLs | Copy a user profile link from their context menu. |
| CopyEmojiMarkdown | CopyEmojiMarkdown | Copy the markup of custom emoji from the emoji picker. |
| VoiceDownload | VoiceDownload | Open the audio file of a voice message in your browser. |
| AlwaysExpandRoles | AlwaysExpandRoles | Show all roles in profile popouts without expanding the list. |
| ForceOwnerCrown | ForceOwnerCrown | Show the actual server owner crown in chat, member lists and profiles, independently of StaffTag. |
| BetterRoleDot | BetterRoleDot | Copy role colours and optionally show both dots and coloured names. |
| PlainFolderIcon | PlainFolderIcon | Use a plain folder icon instead of miniature server icons. |
| NoServerEmojis | NoServerEmojis | Choose which server emoji appear in autocomplete. |
| QuickMention | QuickMention | Insert a mention of the message author into the composer. |
| NoTypingAnimation | NoTypingAnimation | Keep typing indicator dots still without disabling typing indicators. |
| ImageLink | ImageLink | Keep standalone image and GIF links visible above their previews. |
| NoMosaic | NoMosaic | Show multiple image and video attachments separately instead of as a mosaic. |
| ShowAllMessageButtons | ShowAllMessageButtons | Expand the message hover toolbar without holding Shift, keeping the More menu. |
| ViewRaw | ViewRaw | Copy locally cached message, channel and server JSON from context menus. |
| PreviewMessage | PreviewMessage | An eye in the message box shows your message as it will look, only to you, before you send it. |
| MessageLatency | MessageLatency | Show estimated send delays when messages have a usable timestamp nonce. |
| CopyMessageTimestamp | (none) | Copy a message timestamp as Discord full-date markup. |
| CopyMessageQuote | (none) | Copy message text as a Markdown blockquote without sending anything. |
| CopyAttachmentLinks | (none) | Copy non-spoiler HTTPS attachment links from a message. |
| AutoDNDWhilePlaying | AutoDNDWhilePlaying | Changes your status while a game is running and puts yours back afterwards. Needs Detect Running Games. |
| OnePingPerDM | OnePingPerDM | Play only one notification sound per unread DM or group DM, with optional mention exceptions. |
| StreamerModeOnStream | StreamerModeOnStream | Automatically enable Streamer Mode while sharing your own screen in a Discord call. |
| DoNotTrack | (none) | One switch for no activity at all: no game detection, no local Rich Presence connections, nothing shared about what you play or listen to, and no Discord Obsidian badge. |
| BetterSessions | BetterSessions | Enhances the sessions (devices) menu: exact last-used timestamps, custom names saved on your PC, NEW badges for sessions first seen, and optional background checks with a desktop notification for new sessions. |
| CustomRPC | CustomRPC | A Rich Presence you write yourself: type, application name and ID, lines and links, images, buttons, party size and timestamps, in a grouped settings form. |
| MusicRichPresence | MusicRichPresence | Shows what you are listening to from Last.fm, ListenBrainz or a self-hosted ListenBrainz-compatible server as your Discord status (Playing or Listening to), with cover art, links and an optional profile button. |

Plugins are switched on and configured in **⚙ → Rencord Plugins**. It shows a box for each kind
of plugin (Messages, Appearance, Servers & Channels, Friends & Profiles, Voice & Video, Media,
Privacy & Safety, Utility, and Your Plugins); a box opens its plugins as tiles, and a tile opens
the plugin's settings. The search box looks through every plugin and its settings at once.
MessageLogger and ClearURLs start on; the rest start off. A plugin that crashes is turned off
instead of taking Discord Obsidian down.

#### External WebAssembly plugins

Put a folder containing `manifest.json` and `plugin.wasm` under `plugins/` next to
`rencord.json`. The original WASM plugin contribution is by ZroIsHere. Open
**Rencord Plugins → Your Plugins** and choose **Reload** to rescan. Reload
turns off all external plugins, as do logout, switching accounts and restarting.
Discovery reads only manifests. **Enable** shows the module's SHA-256. Compare
it with a trusted copy before confirming. Confirmation checks the bytes again.
The running copy stays in memory until disabled or reloaded. Files are never
watched, unpacked or automatically updated.

**Only enable trusted code.** Plugins can read and rewrite text before sending
or editing it, including DMs. A plugin can remember private text and insert it
into a later message. There are no imports, WASI, start functions, host actions,
incoming events, attachments or account data in the API.

Version 1 uses a manifest such as `{"api_version":1,"id":"example"}`. Use only
these two fields. IDs are 1–48 lowercase ASCII letters, digits, underscores or
hyphens. Duplicate IDs are skipped. Plugins run in ID order after built-ins.
Export one wasm32 memory named `memory` and at least one of `before_send` and
`before_edit`. Both receive the byte count as i32. Reserve the first 16 KiB of
memory for raw UTF-8 input at offset zero, without a terminator. Return i64
zero to leave it alone, or `(offset << 32) | byte_count` for replacement UTF-8.
For example, this module replaces the first ASCII lowercase a at the start of
a message with an uppercase A. Compile the WAT to a binary before installing.
| QuestHelper | (none) | "Watch All" on the Quests page plays all your video quests one after the other, and finished quests are claimed by themselves. It fakes nothing: videos count while they really play in front of you. Discord doesn't allow automating an account, so using it is at your own risk. |

```wat
(module
  (memory (export "memory") 1)
  (func (export "before_send") (param $len i32) (result i64)
    (if (i32.eq (i32.load8_u (i32.const 0)) (i32.const 97))
      (then (i32.store8 (i32.const 0) (i32.const 65))
            (return (i64.extend_i32_u (local.get $len)))))
    (i64.const 0)))
```

The scan accepts up to 64 directory entries, 64 KiB per manifest and 1 MiB
per module. Four guests can run, each with 16 MiB linear memory, one table
of up to 4,096 elements, 128 call levels and 100,000 fuel per call. The host
applies wasmi strict limits and caps types at 1,024, functions at 2,048, globals
at 256, exports at 64, data and element segments at 128 each, locals at 16,384
total and each function body at 64 KiB. Empty inputs and inputs above 16 KiB
are skipped. Output must fit 16 KiB and 2,000 UTF-16 units and contain
non-whitespace text. Bad results and traps leave the previous text intact.
Three failures disable the plugin.

**Themes:** ⚙ → **Themes** takes a Vencord/BetterDiscord theme URL or a local `.css` file, plus
QuickCSS, and lists the `.css` files in Discord Obsidian's themes folder (Open Themes Folder, Add a Theme
File…, or drop one onto the page), one switched on at a time. Rencord follows a theme's `@import`s
(https only), resolves its CSS variables (ClearVision's and CSS's relative colours too) and maps
its colours onto Discord Obsidian. A wallpaper the theme names (`--background-image`, https only) shows
behind see-through panels, with a Transparency slider. A theme made for a see-through window
(Discord Mica and others that clear the page's background) gets one with Windows 11's Mica behind
its panels; elsewhere its see-through colours lie over the base theme's. The font a theme names (`font-family` on
`*`, `body` or `:root`, or `--font-primary` / `--font-code`) is used when it's installed on the
PC; on Linux `system-ui` is the font picked in your desktop's settings, which **Settings →
Appearance → Use System Font** uses without a theme. Layout rules don't carry over.

<details>
<summary><b>Writing a plugin</b></summary>

Implement `rencord::Plugin` in `crates/rencord/src/plugins/` and register it in
`plugins::builtin()`. Every hook has a no-op default:

```rust
pub struct NoReplyMention;

impl Plugin for NoReplyMention {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "NoReplyMention",
            name: "NoReplyMention",
            description: "Don't ping people when replying.",
            authors: &["you"],
            vencord_equivalent: Some("NoReplyMention"),
            default_enabled: false,
        }
    }

    fn before_send(&mut self, _cx: &Cx, msg: &mut OutgoingMessage) -> bool {
        if msg.message_reference.is_some() {
            msg.allowed_mentions = Some(AllowedMentions {
                parse: vec!["users".into(), "roles".into(), "everyone".into()],
                replied_user: false,
            });
        }
        true // return false to cancel sending
    }
}
```

Hooks: `before_send`, `before_edit`, `message_create`, `message_update`, `message_delete`,
`typing`, `reply_mention`, `message_actions` / `run_message_action` (the context menu, and the
hover bar with `hover_bar`), `start` and `stop`. Settings are declared with
`SettingDef::{bool, text, number, select}` and Discord Obsidian draws their UI.

</details>

<a id="privacy"></a>
## 🔒 Privacy and security

- **Logging in** happens on Discord's own login page (password, 2FA, captcha, QR code, passkey),
  shown in an embedded browser (WebView2 on Windows, WebKitGTK on Linux, WebKit on macOS) and
  closed as soon as you're in. Discord Obsidian only receives the session token, keeps it in Windows
  Credential Manager, your Linux desktop's keyring or the macOS Keychain, and only ever sends it
  to discord.com.
- **No telemetry:** Discord Obsidian sends none and doesn't call Discord's tracking endpoints.
- **Blending in:** it presents itself to Discord as Discord's own web client, opens its
  connections as a current browser does, and paces its requests like it, because clients that stand out risk being flagged by Discord's anti-spam.
  That includes your PC's language and time zone, which Discord's login page sends anyway: a
  login that changes them a second after sign-in is one Discord ends.
- **Local data:** so your account opens instantly, a snapshot of it (servers, channels, DMs,
  friends, read states; never the token) and the newest messages of recently opened channels
  are kept in `%LOCALAPPDATA%\Discord Obsidian\cache`, encrypted for your Windows account, and
  deleted when you log out. Settings, saved accounts and the log (`discord-obsidian.log`) are in
  `%APPDATA%\Discord Obsidian\config`. On Linux they're in `~/.cache/discordobsidian` and
  `~/.config/discordobsidian`, on macOS in `~/Library/Caches/Discord-Obsidian` and
  `~/Library/Application Support/Discord-Obsidian`, in folders only your user can open, but not
  encrypted there yet. Versions that kept them under "RustCord" have them moved on the first
  start after the update. The two cookies Discord knows your device by are kept in the same place,
  as a browser would, until you reset or uninstall Discord Obsidian.

<details>
<summary><b>Everything Discord Obsidian connects to</b></summary>

- discord.com and Discord's CDN. The API, gateway and image downloads use proxy
  environment variables and can use a manual proxy set in Windows or macOS.
  With no proxy set they connect directly. Automatic proxy scripts and discovery
  aren't supported by these connections. Windows bypass rules have limited
  support (no `<local>`), and the API and gateway ignore the macOS bypass list.
  The login browser uses its own system settings, so its route may differ.
  Voice sockets and UDP traffic connect directly. As in a browser, a certificate authority that
  your system trusts is trusted here too: an antivirus or a company's proxy that looks into
  encrypted traffic adds one
- Discord's voice latency test, as Discord's desktop app runs it: 1–31 s after RustCord connects
  and every 6 hours, it asks latency.discord.media for the nearest voice regions and pings the
  test servers listed there (a few dozen small UDP packets), so calls start in the region that
  answers fastest. No token or account data goes with it
- jsDelivr, for the Twemoji images (it sees your IP address and which emoji are drawn). When
  it can't be reached, they come from fastly.jsdelivr.net, unpkg.com or raw.githubusercontent.com,
  which then see the same
- the hosts of images, link previews and media players in messages (YouTube, Spotify, Twitch,
  Tenor and so on), as Discord's own client does, and hCaptcha or Cloudflare Turnstile
  (challenges.cloudflare.com) when Discord asks for a captcha
- any theme URL you enter, and the stylesheets (`@import`) and wallpaper a theme names (https only)
- Spotify's Web API, for the Spotify controller and Listen Along, with the Spotify token
  Discord keeps for your connected account
- SoundCloud (soundcloud.com and api-v2.soundcloud.com), for the SoundCloud status (on by
  default; Settings → Activity Privacy), **only while** a SoundCloud tab plays: Discord Obsidian reads
  the public client ID from SoundCloud's home page, then searches for that tab's song (its
  title and artist) to find its page and cover. A song is searched for only when its tab's
  title or address shows it's SoundCloud's, so songs from other sites are never sent. No
  account data goes with it
- Last.fm or ListenBrainz, **only if you turn on** the MusicRichPresence plugin and enter a
  username: Last.fm needs your own API key, and Discord Obsidian then asks ws.audioscrobbler.com what
  is playing now. ListenBrainz asks api.listenbrainz.org, or the API and instance URLs you set
  for a self-hosted server, and may ask coverartarchive.org and musicbrainz.org for cover art
  and links. The service sees your IP address and username, and the plugin's Last.fm API key
  stays on your PC and is never written to the logs
- the Discord Obsidian registry, **unless you turn off** Settings → Data & Privacy → **Show that I use
  Discord Obsidian** (on by default). Discord Obsidian says hello every few minutes with a SHA-256 of
  your user ID, which is what the Discord Obsidian badge is made from, says it's away when you quit,
  log out or go Invisible, and asks about the profiles you open in the same form. The registry stores
  no IDs, but anyone who already knows an ID can ask whether that person uses Discord Obsidian and
  when they were last seen. Turned off, it's asked once to hide you and then not contacted at all.
- GitHub (api.github.com and its release downloads), for automatic updates: an installed
  Discord Obsidian on Windows asks for the latest release a minute after it starts and every 5
  minutes after that (an unchanged answer is a 304), unless you turn them off in Settings → About. It sends nothing about you or your account.
- Mozilla's download server (firefox-settings-attachments.cdn.mozilla.net), **only if you turn on**
  the Translate plugin, the first time you translate from or into a language: it downloads that
  language's Firefox Translations model (and, once, Firefox's 0.9 MB language identification
  model), which Discord Obsidian checks against the SHA-256 built into it.
  The server sees your IP address and which language; messages are translated on your PC and never
  sent, unless you pick MyMemory and Google Translate in the plugin's settings, which then get the
  texts you translate (api.mymemory.translated.net and translate.googleapis.com).
- USRBG (usrbg.is-hardly.online), **only while** the USRBG plugin is on: Discord Obsidian downloads
  the public list of USRBG user banners when the plugin starts (and again if it is switched off
  and on), then loads the banners it shows from the same host. The requests carry no Discord
  token or account data, but the host sees your IP address and which banners are drawn.

</details>

<details>
<summary><b>💾 What the installer does</b></summary>

It is the Inno Setup installer Discord Obsidian always had
(`packaging/windows/Discord-Setup.iss`): for your Windows account only, without administrator
rights, into `%LOCALAPPDATA%\Programs\Discord Obsidian`, with a Start menu shortcut, an optional
desktop shortcut, an optional start at sign-in (into the notification area) and an entry in
**Settings → Apps → Installed apps**. Running a newer one updates Discord Obsidian in place and
keeps your choices, settings and login.

An installed Discord Obsidian looks for a new release on GitHub a minute after it starts and every 5
minutes after that, downloads `Discord-Setup.exe`, checks it against the SHA-256 GitHub lists for it,
and runs it silently from the **Update Ready!** card's Restart, the green button at the top of the
server list or in the title bar, or at the next start: it
closes the app, installs over it and starts it again. **Settings → About** turns that off.

Uninstalling removes the program, its shortcuts and its Installed apps entry; your settings and
login stay. For scripts: `Discord-Setup.exe /VERYSILENT` installs silently.

</details>

<a id="architecture"></a>
## 🏗️ Architecture

| Folder | What's in it |
| --- | --- |
| `apps/rustcord` | The desktop app: UI (egui), account store, background network thread, demo mode |
| `packaging/windows` | The Windows installer, `Discord-Setup.iss` |
| `packaging/linux` | The Linux package: desktop entry, install script, packing script |
| `packaging/macos` | The macOS app bundle and .dmg, and the smoke test GitHub runs on it |
| `crates/discord` | Discord's data models, REST client with rate-limit pacing, gateway |
| `crates/voice` | Voice calls, camera and Go Live, with end-to-end encryption |
| `crates/rencord` | Plugin API, built-in plugins and the theme translator |
| `crates/egui-d3d11` | Draws the windows with Direct3D 11 on Windows (Linux and macOS draw them with OpenGL) |
| `crates/vendor` | egui's window loop, renderer and text engine, patched so text looks as it does in Chrome and a frame that changes nothing isn't drawn, and cpal (microphone and speakers) with fixes for virtual microphones and unplugged devices, wreq (the connection to Discord) with what Chrome's newest handshake needs, and arboard (the clipboard) with a fix for pasting into Wayland programs |
| `server` | The optional registry behind the Discord Obsidian badge (a Cloudflare Worker) |

<a id="faq"></a>
## ❓ FAQ

<details>
<summary><b>Can I get banned for using Discord Obsidian?</b></summary>

Any third-party client is against Discord's Terms of Service, so it's possible. Discord Obsidian does
what it can to look like Discord's own web client: the same identity, the same request pacing
and no automation (the QuestHelper plugin does some; it's off until you turn it on). It can't make guarantees, though.

</details>

<details>
<summary><b>Is my token safe?</b></summary>

You log in on Discord's own page. Discord Obsidian stores the token in Windows Credential Manager (on
Linux, your desktop's keyring; on macOS, the Keychain), sends
it only to discord.com, never writes it to its logs or cache, and has no server of its own that
ever sees it.

</details>

<details>
<summary><b>Does it run on macOS or Linux?</b></summary>

Both, as experimental builds (see [Downloads](#downloads)), macOS on Apple Silicon and Intel.
Everything but the camera, and on macOS Go Live screen sharing; on macOS also no video
attachments, desktop notifications or spell checking yet. On macOS the camera can be tried as an
experiment (Settings → Experimental → Cameras on macOS).

</details>

<details>
<summary><b>There's a black bar at the top and clicks land below the pointer</b></summary>

Some older graphics drivers (often Intel HD Graphics on Windows) draw a window without Windows'
frame in the wrong place. Discord Obsidian checks for this when it starts and switches to Windows' own
title bar by itself; you can also switch it in Settings → System → Use Windows' Title Bar.

</details>

<details>
<summary><b>The window stays empty or looks wrong on Windows</b></summary>

Discord Obsidian draws its windows with Direct3D 11 there, and with OpenGL where that isn't to be had. If
your graphics driver gets it wrong, start Discord Obsidian with OpenGL and
[tell which graphics card you have](https://github.com/VRonGitHub/RustCord/issues):

```sh
& "$env:LOCALAPPDATA\Programs\Discord Obsidian\Discord Obsidian.exe" --opengl
```

</details>

<details>
<summary><b>Can I use my Vencord plugins?</b></summary>

Not directly. Vencord plugins patch Discord's web code, which Discord Obsidian doesn't have. Popular
ones are ported to [Rencord](#rencord) by hand, and Vencord/BetterDiscord themes work for colours.

</details>

<details>
<summary><b>Why does it look exactly like Discord?</b></summary>

That's the point: the same Discord you know, without the browser underneath. Sizes, colours,
icons and behaviour are taken from Discord's web client and rebuilt natively.

</details>

## 🤝 Contributing

Bug reports, ideas and pull requests are welcome: open an
[issue](https://github.com/yksaionara/discord-obsidian/issues) to start. Before a pull request, please
run `cargo test --workspace` and `cargo clippy --workspace`. By contributing you agree that your
contribution is released under the project's licence.

Found a security problem? Please [report it privately](https://github.com/yksaionara/discord-obsidian/security/advisories/new)
instead of opening an issue (see [SECURITY.md](SECURITY.md)).

## 📜 License

Discord Obsidian is released under the [PolyForm Noncommercial License 1.0.0](LICENSE):

- ✅ Use it, change it and share it for free, for anything noncommercial.
- ✅ Credit is required: every copy and every project built on Discord Obsidian's code must keep this line:
  `Required Notice: Copyright (c) 2026 VRonGitHub (https://github.com/VRonGitHub/RustCord)`
- ❌ No commercial use: you may not sell Discord Obsidian or a version of it, or use it to make money.

The voice crate (`crates/voice`) is adapted from an MIT-licensed project and stays under
MIT OR Apache-2.0 (see its [NOTICE](crates/voice/NOTICE.md)). Third-party code and assets keep
their own licences: see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Discord's name, logo,
artwork and fonts belong to Discord Inc. and its licensors and aren't covered by Discord Obsidian's licence.

<div align="center">
<sub>Made with 🦀 and Rust. Not affiliated with Discord Inc.</sub>
</div>
