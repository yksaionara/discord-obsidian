# Discord Obsidian

Built on RustCord (egui, Rust): `apps/rustcord` is the app, `crates/discord`
Discord's API and gateway, `crates/voice` calls, Go Live and the camera,
`crates/rencord` the plugins. The README's Architecture section says more.

- Build and test with plain cargo: `cargo build -p rustcord`,
  `cargo test -p voice screen`. Test only what changed while working; run
  `cargo test --workspace` before the last commit of a piece of work.
  Linux needs the libraries `.github/workflows/linux.yml` installs.
- Windows-only code (`*_windows.rs`, Go Live capture, the updater) doesn't
  build on Linux. `.github/workflows/windows.yml` builds and tests it on
  every push to `main` and `claude/**`, and makes `Discord-Setup.exe` as the
  run's artifact. Release branches, `claude/obsidian-<version>`, build only
  when it is run by hand. After a release `main` is moved up to it: other
  branches' builds reuse the dependencies compiled there.
- The app is named Discord Obsidian wherever it shows a name (`APP_NAME`,
  sentences, all 32 `apps/rustcord/i18n/*.json`, whose keys are the English
  text: change a key there with the code). Folder, credential, registry and
  crate names stay RustCord's.
- Releases: Discord Obsidian's own installer, `packaging/windows/Discord-Setup.iss`
  (Inno Setup, the AppId Discord Obsidian always had), put on a GitHub
  release of yksaionara/discord-obsidian as `Discord-Setup.exe`, with the
  version in `Cargo.toml` above the last. Every installed copy updates from
  there (`apps/rustcord/src/updater.rs`), the Discord Obsidian 0.5.x before
  this base included. Running the Windows workflow by hand with "draft
  release" ticked puts the installer on a draft release of that version;
  publishing it reaches everyone's PC within a minute, so only the user
  publishes (on GitHub's Releases page).
- Calls keep the Drover-style preamble (`crates/voice/src/transport.rs`,
  `send_preamble`) that gets them through the UAE's blocking, and Go Live
  offers up to 360 fps (`voice::STREAM_FPS`).
- Memory is a product goal: keep changes lean, share data rather than copy
  it, and make per-frame or per-event work touch only what changed.
- Docs (README, module comments) describe how things work now; history and
  measurements go in the commit message.
