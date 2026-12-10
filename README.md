# STDGames launcher runtime

Plans and launches games (native Linux, Windows through Proton/Wine, ROMs
through emulators) inside a Conty sandbox, with optional Steam Linux
Runtime, Steam API emulation and cgroup supervision layers.

A launch is a **plan**: one *runner* builds the base command, and at most one
*layer* per *slot* (Sandbox, Runtime, Compat, SteamApi, Supervision,
Tooling) wraps it. Plans are resolved from a cascade of TOML files:
`defaults/global.toml` → `defaults/runners/<runner>.toml` → the game's own
file → the selected mode.

## Layout

| Crate | Role |
| --- | --- |
| `stdg-core` | Data model and traits, no I/O |
| `stdg-plan` | Config cascade and plan validation |
| `stdg-registry` | Runner/layer catalog |
| `stdg-exec` | Pipeline execution, process spawning, cgroups |
| `stdg-runners-*` | Native, Windows and emulator runners |
| `stdg-layers-*` | Sandbox, runtime, compat, Steam API and supervision layers |
| `stdg-saves`, `stdg-settings` | Save profiles and settings presets |
| `stdg-steamcloud` | Steam login and Steam Cloud sync |
| `stdg-depot` | Game download format: manifests and chunks |
| `stdg-server` | The `stdgames-server` binary, which publishes and serves games |
| `stdg-cli` | The `stdgames` binary |


## Build

The toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it on
first use.

```sh
cargo build --release
```

## Run

From the repository root (paths are resolved relative to it):

```sh
# Print the resolved plan without launching anything
cargo run -p stdg-cli -- explain --game windows-example --mode desktop

# Launch for real
cargo run -p stdg-cli -- run --game repo --mode steam

# Open a shell inside the fully wrapped environment instead of the game
cargo run -p stdg-cli -- run --game repo --mode steam --shell
```

Game configs are looked up in `games/` then `examples/games/`.

### Conty and user namespaces

Conty mounts its image with FUSE. When `fusermount3` (or `fusermount`) is not
setuid root, the launcher runs Conty through `unshare` so it can mount without
it. Set `STDG_CONTY_USERNS=1` or `0` to force this on or off. On the Nvidia
proprietary driver, user-namespace mode needs a Conty built with
`../container`'s `patch-conty.sh`.

### Steam API modes

| Layer | Library replaced | Directory overlay |
| --- | --- | --- |
| `steamapi-native` | no | no |
| `steamapi-emu` | yes (`replace_lib`, default `true`) | optional (`overlay_dir`) |
| `steamapi-onlinefix` | optional (`replace_lib`, default `false`) | yes (`overlay_dir`, required) |

Every `steam_api64.dll`/`steam_api.dll` (Windows) or `libsteam_api.so` (Linux)
in the game is replaced by `lib_x64` or `lib_x86`, picked from its ELF/PE header;
`target_lib_relpath` pins a single file. `overlay_dir` is laid read-only over
the game dir (needs bwrap ≥ 0.9 in Conty); writes go to the save profile.

### Save profiles

The game dir is never written: it is mounted as an overlay and every write
(Source `.cfg` files, logs...) lands in the current profile. Save locations
come from the [Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest)
(matched by `app_id`), then from the game's `[saves]` section, and are
bind-mounted from the profile.

```toml
[saves]
manifest_name = "R.E.P.O."                   # default: looked up by app_id
paths = ["<winAppData>/Studio/Game"]          # Ludusavi syntax, added to the manifest's
profile = "main"                              # default: the current profile
steam_cloud = true                            # sync with the game's Steam Cloud (app_id)
```

Profiles live in `~/.local/share/stdgames/saves/<game>/<profile>/`: `root/`
holds the game dir writes, `paths/` the save dirs. The `default` profile adopts
saves already on disk the first time it runs; other profiles start empty.
A profile is locked while a game uses it: a second launch, `new --from` or
`export` on it fails until the game exits.

```sh
cargo run -p stdg-cli -- saves update-manifest      # download the manifest (needs curl)
cargo run -p stdg-cli -- saves list --game repo
cargo run -p stdg-cli -- saves new --game repo --name speedrun --from default
cargo run -p stdg-cli -- saves use --game repo --name speedrun
cargo run -p stdg-cli -- saves export --game repo --name speedrun --out sr.tar.gz
cargo run -p stdg-cli -- saves import --game repo --name shared --file sr.tar.gz
cargo run -p stdg-cli -- run --game repo --mode steam --profile shared
```

### Steam Cloud

With `steam_cloud = true`, a launch pulls the game's Steam Cloud files into the
profile before the game and pushes its changes after it, as the Steam client
does but without it. Cloud names like `%WinAppDataLocalLow%Studio/Game/x.sav`
land in the launch's save dirs; new files are sent when they sit next to the
cloud's files with one of their extensions (so logs stay out). When both sides
changed a file, the newer wins and the other copy goes to
`.steam-cloud-conflicts/` in the profile. Offline, the game starts anyway.

```sh
cargo run -p stdg-cli -- steam login                 # password + Steam Guard, once
cargo run -p stdg-cli -- steam cloud 3241660         # list a game's cloud files
cargo run -p stdg-cli -- steam pull --game repo --mode steam   # sync by hand
cargo run -p stdg-cli -- steam push --game repo --mode steam
```

The login is a refresh token in `~/.local/share/stdgames/steam-cloud/login.json`
(readable only by you, valid for months). Files a game keeps through the Steam
API only (`<root>/userdata/...`, no `%Token%` in their name) are not synced.

### Clients (stores, emulators)

A config with a `[client]` section (`examples/clients/steam.toml`) is a client:
a program games need running first (`needs = ["steam"]`).

```sh
stdgames client start steam    # in the background, waits until ready
stdgames client status
stdgames client stop steam     # or --all: every client stdgames started
stdgames session end           # stops clients with stop_after = "session"
```

- `stop_after = "never"` (default) keeps a client running across players;
  `"session"` stops it at `stdgames session end` (café kiosk script).
- At logout, `examples/session/stdgames-clients.service` runs
  `client stop --all`, so `[persist]` files are saved one last time. They are
  also saved every `interval` seconds, and when the launcher gets SIGTERM.
- Epic games: `needs` Legendary through the windows runner's `epic` mode.
  Log in once with `stdgames client start legendary` in a terminal; the game
  sets its Epic app name: `[modes.epic] layers = [{ id = "epic", params = { app = "..." } }]`.
- Emulators: a manifest in `emulators/` with `client = "mgba"` runs ROM games
  (`target = { kind = "rom", value = "gba" }`) with that client's program,
  home and kept files; `stdgames client start mgba` opens it alone.
  Examples: mGBA (GBA), Eden (Switch), RetroArch (NES, SNES, Sega; the
  manifest names the core, `-L snes9x`). All three come with the conty-games
  image; their homes are in scratch space.
- `[persist]` stores hold logins: they are `0700`/`0600`, and live outside the
  save profiles, so `saves export` never includes them.

### Variables in config strings

Every string (`root`, `executable`, `args`, `env`, `command_prefix`, layer
params) is expanded after the cascade:

| Syntax | Value |
| --- | --- |
| `${env:NAME}`, leading `~` | environment variable / `$HOME` |
| `${game.id}`, `${game.root}`, `${game.executable}` | resolved game config |
| `${mode.id}`, `${runner.id}` | the plan |
| `$$` | a literal `$` |

```toml
prefix_path = "~/.local/share/stdgames/prefixes/${game.id}"
```

An unknown or unset variable is a configuration error.

## Game downloads

A game config with `install` comes from the game server (see below); its
`root` defaults to the install. The launcher's `[download]` in
`defaults/global.toml`:

```toml
[download]
server = "https://games.example.org"
# token_file = "${storage.data}/download/token"   # default
# dir = "${storage.scratch}/games"                # default
```

```toml
# games/repo.toml
install = { game = "repo" }   # the id on the server; no `root` needed
```

```sh
stdgames download token          # asks the token and keeps it (0600)
stdgames download list           # games on the server, installed or not
stdgames install --game repo     # also resumes an interrupted install
stdgames update                  # every installed game, or --game repo
stdgames download status
stdgames uninstall --game repo
```

- **On a launch:** a game with `install` is installed or updated first. If
  the server can't be reached, the installed version starts anyway.
- **Updates:** only changed chunks are downloaded; the rest is copied from
  the installed version. `current` switches once the new version is
  complete.
- **Running games:** a running game holds its version, so an update leaves
  it in place and removes it later.
- **Resume:** progress is saved every 2 s, so an interrupted download only
  repeats the last few seconds.

### Sharing with the LAN

Machines share their installed games: an install asks LAN peers first and
uses the game server only for what no peer can give.

```toml
[download.lan]
enabled = true      # default
port = 41235        # UDP discovery; also the TCP port served on, if free
peers = []          # "host:port" asked directly when multicast is blocked
```

```sh
stdgames download serve     # share until stopped; examples/session/stdgames-share.service
```

- **Discovery:** machines announce their versions by UDP multicast on
  `239.255.77.77` (TTL 1, so the LAN only). An install also asks for its
  version and waits up to 1.5 s for answers.
- **Access:** a peer only serves a chunk to a request naming the version's
  manifest id, which comes from the game server with a token.
- **Checks:** every chunk is checked against its hash on both sides. A peer
  that fails or sends bad data is dropped, and its chunks come from the game
  server.

## Playing from the server (sshfs)

An alternative to the download: a game on the game server can also be
played straight from a server's disk, without installing it. The server
shares the games' folders over SSH (e.g. the
[serverfs](https://github.com/5TDGames/sshServerFS) container, with its
read-only `std` user), each in a dir named like the game's `install` id.
They are mounted read-only with sshfs, from a storage with `sshfs = { ... }`
that `[download] remote` names:

```toml
# defaults/global.toml
[download]
remote = "remote"
[storage.remote]
candidates = ["/goinfre/${env:USER}/stdgames-remote"]   # the mountpoint
sshfs = { host = "games.example.org", port = 2222, user = "std", identity = "~/.ssh/id_ed25519" }

# games/GAME.toml: downloadable, and playable from the server
install = { game = "GAME", remote = true }
```

`stdgames run --game GAME --mode MODE --remote` plays it from the server
(nothing is downloaded); without `--remote` it is installed and played as
usual. The front offers it as "Play from server" in the PLAY / INSTALL menu.

Keep the mountpoint under a Conty `host_dirs` entry so the game sees it.
The game's save overlay makes its dir writable, the writes staying local.

When `fusermount3` is setuid root, the share is mounted on the host before
the launch and stays mounted. Otherwise (as for Conty, see above) FUSE only
mounts inside a user namespace: the share is mounted in the game's own
namespace, in front of Conty, and unmounted when it exits.

Logins use the key only (no prompt); a new server is trusted on first use
and kept in `~/.ssh/known_hosts`. sshfs runs the host's `ssh`. Without
sshfs on the machine, `tools/build-sshfs.sh` builds a static one with
Docker into `examples/sshfs`, the Conty layer's default `sshfs_path`.

## Game server

`stdgames-server` publishes installed game folders and serves them to the
launcher. A library is a folder of plain files:

```
games/<game>.json        versions, the latest one first to install
manifests/<id>.json      a version's files and their chunks
chunks/ab/<id>.zst       zstd chunks named by the BLAKE3 hash of their content
tokens.toml              users, token hashes and the games they may download
```

Files are cut into chunks of about 1 MiB at content-defined boundaries. An
update only adds the chunks that changed, and identical chunks are stored
once.

```sh
stdgames-server -L /srv/games publish --game repo --version 2026-12-09 /path/to/REPO
stdgames-server -L /srv/games token add --name alice --games repo,freeways  # prints the token once
stdgames-server -L /srv/games serve --listen 0.0.0.0:8080
stdgames-server -L /srv/games gc --keep 2      # drop old versions and their chunks
```

Every request needs `Authorization: Bearer <token>`:
- `GET /v1/games` lists the games the token may download;
- `GET /v1/games/<game>` gives the game's index;
- `GET /v1/manifests/<id>` and `GET /v1/chunks/<id>` serve only what belongs
  to those games, with `Range` support.

Publishing, `gc` and token changes apply within 2 s, without a restart. The
server speaks plain HTTP; put a TLS reverse proxy (e.g. Caddy) in front of it
on the internet.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). CI runs exactly:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo nextest run --workspace --all-features
cargo test --doc --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo deny check
cargo machete
```
