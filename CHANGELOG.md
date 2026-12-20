# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- UI: a 42 PROJECTS page listing 42 student game projects, from the server's
  `projects/` dir (synced and cached with the configs) or a local one. A
  project linked to a game config can be played from its card. A panel
  invites students to ask for theirs to be added on Discord.
- UI: opening the launcher adds it to the desktop's applications
  (`~/.local/share/applications/stdgames.desktop`) when there is no entry.
- UI: animated GIF, WebP and PNG pictures play in a loop in a game's
  carousel, viewer and description, and so do the description's short muted
  videos (Steam's GIFs are now WebM loops), instead of waiting for a click.
- UI: a LAUNCHERS page with the clients and emulators (state, start, stop),
  which were a panel of Settings.

### Removed

- UI: the Library panel of Settings (folders, storages, Open folder, Rescan).
- Download tokens: `stdgames download token`, the UI's Token button and
  dialog, and `downloads::set_token`. The game server allows IP addresses
  instead; a refused one is named in the error. `[download] token_file` is
  ignored.

### Changed

- UI: a game page's pictures load four at a time, its description and loops
  first, and only the rows that changed are redrawn: Balatro's loops play
  within half a second of opening it instead of two and a half.
- UI: the accent (lines, buttons, selections) is blue in the dark theme; it
  stays pink in the light one.
- UI: game cards, in the library and on Home, are the whole banner, larger,
  with the name and tags on it; an image of another shape is fitted, not
  cropped. The running game is marked. Hovering a card plays the game's first
  trailer, muted. Home's random pick has its title and
  buttons in the bottom left corner.
- UI: on the game page, the tags are in the banner's top left corner and the
  actions on the banner, under the name.
- UI: the game page ends with its trailers and screenshots in a page-wide
  carousel again (neighbours beside the shown one, endless, moved by the
  arrows, a click or a drag), instead of a stage and a thumbnail strip.
- The target and runner `native-linux` are now `linux`, and their defaults are
  read from `defaults/runners/linux.toml`. `target = { kind = "native-linux" }`
  still works.
- An install takes the data it shares with any installed game or package from
  the disk, not only with the version it replaces.
- UI: what a launch installs shows with its progress, on the game's page and in
  the toast.
- UI: the toast at the bottom right says, on every page but the game's own,
  what starts, runs or failed, besides what downloads, and when an install
  ends. A click opens the game's page, "Log" its log; an end stays until seen
  or closed.
- The `examples/` configs are only a fallback: example games, clients and
  emulators are ignored once `games/`, `clients/` or `emulators/` holds a
  config (working dir, server cache or `$STDG_CONFIG_DIR`).
- One binary: the UI is built into `stdgames`, which opens the window when
  run with no command (or `stdgames ui`). The Slint crate `stdg-poc-slint` is
  now the library `stdg-ui`; `stdg-cli`'s `ui` feature (default) pulls it in.
  The bundle ships only `stdgames`.

### Added

- Packages: `${package.NAME}` in a config is a folder of the game server
  (Proton, a Steam API emulator, a fix), installed with the game, in parallel.
  Only those the launched mode uses are fetched. Identical files are shared
  between packages with hard links.
- `[download] preload`: packages fetched while the launcher is idle
  (`stdgames download preload` from a terminal); paused by a launch or install.
- `steamapi-onlinefix` and `steamapi-emu`: `common_dir`, laid over the game
  under `overlay_dir`.
- UI: a download indicator. What a launch downloads before the game (Conty
  fetching and installing the host's NVIDIA driver, or any `curl -#` bar) shows
  in the game page's notice, and on every page in a toast at the bottom right
  with its progress; installs and updates show there too. A click opens the
  log, where the progress bar takes one line instead of hundreds.
- UI: a tray icon (StatusNotifierItem, via `ksni`; in an X11 tray, such as
  polybar's or i3bar's, where there is none, without the tooltip). Its tooltip and menu say
  what runs and downloads; its menu shows the window, stops the game, or quits
  (stopping the game first). Closing the window keeps the launcher in the tray
  (Settings → Appearance → Close button, kept in `gui.toml`); without a tray,
  closing quits as before, now stopping a running game.
- Game page: trailers and screenshots in a viewer (stage, thumbnail strip,
  full-window view with arrow keys and Esc) and the full description, ported
  from the `slint` branch: Steam's HTML as headings, paragraphs, lists,
  pictures (AVIF too) and muted video loops. Videos play in the window
  through `ffmpeg`, with sound, pause and seek; Steam's HLS trailers pick a
  720p variant. Only the open game's pictures are downloaded.
- `[metadata] movies`: a game's own videos (files or URLs).
- UI: logs, paths, ids and messages can be selected and copied (Ctrl+C,
  Ctrl+A): the log viewer is one text, so a selection spans lines, and has a
  "Copy all" button.
- `LICENSE`: the project is free software under the GNU GPL v3 (`GPL-3.0-only`).
- Configs from the STDGames server (`docs/server.md`): `games/`, `clients/`,
  `defaults/` and `emulators/` are copied into
  `<data home>/stdgames/server-cache/config/` at startup (CLI and UI),
  downloading only changed files, checked by SHA-256, and deleting removed
  ones. A server that is down keeps the cached copy. Configs are looked up
  in the working dir, then that cache, then `$STDG_CONFIG_DIR`.
  `stdgames server sync` copies them by hand; `STDG_NO_SYNC=1` skips it.
- HTTPS only: the server address and `[download] server` must be
  `https://` (`http://` to this machine, or anywhere with
  `STDG_ALLOW_HTTP=1`). `STDG_SERVER_CA` (and `[download] ca_file`) adds a
  PEM CA to Mozilla's roots, for a LAN server with its own CA.
  `tools/bundle.sh` builds in `STDG_SERVER_URL` and bundles
  `STDG_SERVER_CA_FILE`.
- `stdg-net`: the one HTTP agent factory (TLS roots, timeouts) used for the
  server, the game server, Steam and the UI's images.
- Game metadata from the STDGames server (`docs/server.md`). The address is
  `$STDG_SERVER`, else `STDG_SERVER_URL` at build time, else none (local
  only); `STDG_SERVER=` forces local only. `stdgames server [--ping]` shows
  which is used. Each value a `[metadata]` section leaves out comes from the
  server, in the user's language, cached under
  `<data home>/stdgames/server-cache/metadata/` for offline use. Games
  without a Steam `app_id` can set `[metadata] igdb_id`. The UI fetches it in
  the background.
- `tools/bundle.sh`: builds the launcher in an Ubuntu Jammy container and
  bundles it with Conty and sshfs into one self-extracting executable (the UI,
  or `stdgames` given arguments). `--global FILE` and `--games DIR` bundle
  configs too.
- `STDG_CONFIG_DIR`: a second root for `defaults/` and the game config dirs,
  searched after the working dir.
- Playing from the server, an alternative to the download: games with
  `install = { game = "...", remote = true }` can also run straight from the
  storage `[download] remote` names, a `[storage.NAME]` with `sshfs = { host,
  port, user, path, identity }` mounted read-only from an SSH server (the
  serverfs container). `stdgames run|explain --remote`, and "Play from
  server" in the front. Mounted on the host when `fusermount3` is setuid
  root, else in the game's own user namespace in front of Conty.
  `tools/build-sshfs.sh` builds a static sshfs for machines without one.
- Games from the game server (`stdg-download`): `install = { game = "..." }`
  in a game config and `[download]` in `defaults/global.toml`. Launches
  install or update first. Updates only download changed chunks, an
  interrupted download resumes, and a running game keeps its version.
  `stdgames install|update|uninstall` and `stdgames download
  token|list|status`.
- Games are shared on the LAN: `stdgames download serve` offers the
  installed versions, found by UDP multicast or a static `peers` list
  (`[download.lan]`). Installs take chunks from peers first, checked against
  their hash, and fall back to the game server.
- `stdgames-server` (`stdg-server`) publishes installed game folders as
  content-defined, zstd-compressed chunks named by their BLAKE3 hash
  (`stdg-depot`). Updates only add changed chunks; `gc` drops old versions.
  It serves them over HTTP with per-user tokens limited to chosen games,
  and supports `Range`.
- Steam Cloud for save profiles: `[saves] steam_cloud = true` pulls the
  game's cloud files before a launch and pushes changes after it, through
  the protocol the Steam client uses (`stdg-steamcloud`). Conflicts keep
  the older copy in `.steam-cloud-conflicts/`; offline launches still
  start. `stdgames steam login|logout|cloud|pull|push`.
- `stdgames settings capture` also reads a preset's INI, JSON and registry
  values back from the game and writes them into the game config, keeping
  its comments and layout; keys the game's files lack are listed and kept.
- Registry settings wait up to 10 s for Wine to leave the prefix (its
  wineserver would overwrite `user.reg`), then are skipped with a warning;
  `settings capture` refuses while Wine runs there.
- Emulators as clients: an emulator manifest with `client = "<id>"` runs ROM
  games with that client's program, env, `setup` and `persist` files, so the
  emulator alone and with a game share configs and BIOS files;
  `if_running = "new-instance" | "error"`. Manifests load from `emulators/`
  then `examples/emulators/`, in name order. A ROM game also gets its
  emulator client's `[saves] overlays`. Examples, all from the conty-games
  image with their homes in scratch: mGBA (`mgba`, GBA), Eden (`eden`,
  Switch; keys and firmware shown from shared storage) and RetroArch
  (`retroarch-nes`, `retroarch-snes`, `retroarch-sega`, each naming a core).
- `[[host_env]]` in `defaults/global.toml`: env added on machines fitting a
  `match` (as settings presets). With an AMD card, `DRI_PRIME=1` renders
  games on it, not on the GPU drawing the desktop (which froze it).
- Epic Games through Legendary: `examples/clients/legendary.toml` (downloaded
  into scratch, login kept with `[persist]`) and the windows runner's `epic`
  mode. Its `epic` layer adds the login args from `legendary launch --json`,
  importing the game dir into Legendary first; the game sets `app`.
- `[client] interactive`: a client needing the terminal (a login prompt) is
  never started in the background; a game needing it stops with a hint.
  Ready checks running a command poll every 2 s.
- `[client] setup`: a host command run when `creates` is missing (e.g. a
  download). After a game, the `persist` files of its `needs` are saved
  again, as host tools may have changed them (a refreshed login).
- `[client] stop_after = "session"` and `stdgames session end`: stop such
  clients when a player leaves (default `never`). `client stop --all` stops
  every client stdgames started; `examples/session/stdgames-clients.service`
  runs it at logout.
- `[saves] overlays`: a read-only `lower` (e.g. a prebuilt install on shared
  storage) shown under a writable dir that keeps every write, as the host sees
  it; skipped when `lower` is missing. `scripts/publish-steam.sh` copies an
  up-to-date Steam, without logins, user data or games, to
  `/sgoinfre/stdgames/clients/steam`; `examples/clients/steam.toml` uses it,
  so a new machine starts Steam in seconds instead of a 3 GB download.
  `frozen` mode skips Steam's update check.
- `[client] running.name`: a client started any other way (by hand, by a
  script) is found by its process name, used as ready and never stopped;
  `name = "steam"` in the Steam example. `running.process` takes a list.
- `[saves] root_store`: game-dir writes (caches, logs) go to
  `${storage.scratch}/saves` by default; `<base>/...` save rules are bound
  from the profile, seeded from the game dir. They stay in the profile when a
  rule names files right in the game dir, or the profile's `root/` has files
  from before (`explain` says why); `"profile"` forces it.
- `stdgames storage`: each storage location and its size, with
  `warn_above_mb` (200 for `data`). `saves list` shows each profile's size.
- `conty` layer `data_dir` (`CONTY_DATA_DIR`, conty-games images): Conty's
  overlays and NVIDIA drivers out of `~/.local/share/Conty`.
- Default `env`: `XDG_CACHE_HOME`, `DXVK_STATE_CACHE_PATH` and
  `VKD3D_SHADER_CACHE_PATH` in `${storage.scratch}/cache/<game>`, created
  before the launch.
- Clients (stores, emulators): a config with `[client]` (`running.process`,
  `ready` file or command, `stop_timeout`) in `clients/`. `stdgames client
  start|stop|status`; `needs = ["steam"]` on a game, mode or runner mode starts
  it in the background first. `examples/clients/steam.toml` runs Steam in Conty
  from scratch space.
- `[persist]`: small files (logins, configs) copied from `dir` to a kept store
  after and during the launch, and back before the next one.
- `[storage.NAME]` in `defaults/global.toml` and `${storage.NAME}`: per-machine
  locations, first usable candidate wins (`scratch`, `shared`, `data`).
- `[saves] game_dir = "direct"` leaves the game dir writable, without overlay.
- `conty` layer `host_dirs`: host dirs bound whole (e.g. `/goinfre`), for
  paths outside the dirs Conty binds itself.
- Game settings presets (`stdg-settings`): `[[settings]]` in a game config
  copies `files` and sets `ini` keys before every launch, on machines matching
  `match` (`hostname`, `machine_id`, `gpu_vendor`, `gpu_device`,
  `kernel_at_least`, `kernel_below`); first match wins. Targets follow the
  launch's mounts (save profile, game dir overlay). `stdgames settings show|capture`.
  `json` sets keys (dotted or JSON pointer) keeping key order and layout;
  `registry` sets Wine `user.reg`/`system.reg` values (`dword`, `qword`,
  `string`, `cstring` for Unity, `hex`, `raw`), skipped until the prefix exists.
- Save profiles (`stdg-saves`): save locations from the Ludusavi manifest and
  `[saves] paths`, bind-mounted from `~/.local/share/stdgames/saves/<game>/<profile>`.
  `stdgames saves update-manifest|list|new|use|export|import`, and `--profile`
  on `run` and `explain`. A profile is locked while a game uses it.
- MSRV is now 1.89 (`File::try_lock`).
- `Layer::wine_prefix`, so outer layers know where the Wine user dirs are.
- `steamapi-emu` replaces every Steam API library found in the game with the
  matching-arch replacement (`lib_x64`, `lib_x86`), for Windows and Linux
  games; `overlay_dir` optionally overlays extra files.
- `steamapi-onlinefix` overlays `overlay_dir` on the game dir (writes are kept
  in `overlay_state_dir`, default `~/.local/share/stdgames/overlays/<game>/<layer>`);
  `lib_x64`/`lib_x86` with `replace_lib = "true"` optionally replace the library.
- `BindMode::Overlay`, mounted by Conty with bwrap `--overlay`.
- `${env:NAME}`, `~`, `${game.root}`, `${game.id}`, `${game.executable}`,
  `${mode.id}` and `${runner.id}` expansion in every config string.
- `stdgames run --shell` opens a shell inside the wrapped environment.
- `SandboxLevel` type for Conty's `sandbox_level`, parsed at config load.
- Pinned toolchain, workspace lints, rustfmt/clippy/cargo-deny configs, CI.
- `stdg-launcher` is the runtime's library API for front ends: storages,
  clients, downloads, save profiles, the Steam login and Steam Cloud syncs,
  as functions returning data. Long calls report progress through a callback
  and take a cancel flag; a cancelled install resumes like an interrupted
  one (`stdg_download::install_cancellable`). The Steam login is step-wise
  (`PendingLogin::poll`), with no terminal. `stdgames` is a thin layer over
  it, its output unchanged; launching stays in `stdgames run`.

### Changed

- Emulator manifests are looked up in every config root (`emulators/` in
  the working dir, the server's cache, `$STDG_CONFIG_DIR`), like other
  configs.
- Root certificates come from `webpki-root-certs` instead of `webpki-roots`
  (same Mozilla list), so extra CAs can be added to them.

- Steam's public store assets fill in missing images only when no server is
  configured. HTTP clients share one `ureq`/`rustls` setup
  (`stdg_launcher::server::http_agent`, workspace dependencies).
- ROM games keep game-dir writes in the save profile by default: emulators
  save next to the ROM.
- Windows prefixes default to `${storage.scratch}/prefixes/<game>`, one per
  game.
- `explain` is easier to read: the command is a tree (one option per line,
  nested by wrapper, outermost first), colored per layer, and each argument
  Conty writes for another layer (`--bind` of a mount, `--setenv` of a
  variable) says which one (`◂ proton`). Mounts and variables are listed by
  layer. `-v` adds layer params, mount details, variable values and settings
  writes; `--linear` prints the exact command on one line, shell-quoted;
  `--full-paths` keeps the home path instead of `~`; `--color auto|always|never`.
- The game dir is always read-only: the new `saves` layer (a mandatory
  `Saves` slot, filled in every plan) overlays it and sends every write to the
  current save profile.
- `steamapi-onlinefix` / `steamapi-emu` `overlay_dir` is now a read-only
  layer under the profile's writes; `overlay_state_dir` is removed.
- `Layer::container_needs` takes the `LaunchCtx`.
- Conty's user-namespace mode is no longer a `userns` layer param: it is on
  when fusermount is not setuid root, and `STDG_CONTY_USERNS=1`/`0` forces it.
- Missing required layer parameters (`proton_path`, `prefix_path`,
  `depot_path`, `app_id`, `replacement_lib_path`...) are now configuration
  errors instead of silently defaulting to empty values.
- An invalid `defaults/*.toml` file is now an error instead of a warning.
- `LaunchCtx::dry_run: bool` replaced by `LaunchCtx::run_kind: RunKind`.
- `ProtonLayer::version` / `WineLayer::version` are now `Option<String>`.
- `Layer`, `Runner` and `SessionGuard` now require `Debug`.
- The CLI reports full error chains; `run` exits with the game's exit code
  (or `128 + signal`).
- Warnings from the executor and layers go through `tracing`.

### Fixed

- UI: videos jumped back a couple of frames now and then on machines with two
  GPUs; the window is drawn with OpenGL first, Vulkan only without it.
- UI: buttons follow their text's width: the launch mode's arrow left its
  button with a longer mode (`steamemu`).
- UI: on the first launch, Home showed the first game and no picks once the
  server's configs arrived, instead of a random pick.
- An install on a slow disk no longer fails with "`<id>.state`: No such file or
  directory": several threads could save its progress at once.
- LAN sharing no longer waits up to 40 ms per chunk (`TCP_NODELAY`).
- Game page: the end of an install, update or uninstall shows once, with its
  error, in the notice; the strip below said it again. An old install error no
  longer hides the error of the next launch.
- A relaunch after a game ended no longer fails with "fusermount3: failed to
  access mountpoint /tmp/conty_.../mnt": the session's cgroup kill leaves
  Conty's image mount dead, and the Conty layer now unmounts dead ones first.
  Its unionfs overlay (`~/.local/share/Conty/overlayfs_*/merged`, "mkdir:
  can't create directory ... Socket not connected") is cleared the same way.
- SIGTERM, SIGINT and SIGHUP are passed to the game instead of ending the
  launcher, so it still saves `[persist]` files and cleans up (logout,
  `kill`). A wrapper killed before writing its status file reports its own
  status, not 127.
- `[persist]` stores are `0700` and their files `0600`; a store inside the
  save profiles is refused, so `saves export` never carries logins.
- Two launches at once no longer both start a client: a lock covers the
  check and the start.
- Proton/Wine games: the Steam client's `steamapps/shadercache` is writable in
  the game container, so Mesa's shader cache works there.
- `steamapi-native` finds `steamclient.so` in the running client's `.steam`
  (e.g. a client in scratch space) and no longer warns.
- Save and settings paths of Windows games match the prefix's dirs ignoring
  case, like Wine (`semiwork/Repo` binds over `semiwork/REPO`); the default
  profile also adopts saves when its dir exists but is empty.
- `steamapi-emu`: `target_lib_relpath` was ignored when searching the game
  root for the library to replace.
- Supervision: failing to enable the subreaper fallback was silently ignored.
- `kill_all` could truncate a pid with an `as` cast and ignored `kill` errors.

### Removed

- `stdgames-server` (`stdg-server`) moved to its own repository,
  [gamefetch](https://github.com/Equoo/gamefetch). `stdg-depot` stays here:
  the launcher and gamefetch share it.
- `SteamApiEmuLayer`, `EmuVariant`, `SteamApiOnlineFixLayer` and the
  `replacement_lib_path` param (now `lib_x64`/`lib_x86`).
- The stale Tauri/npm `build.yml` workflow.
