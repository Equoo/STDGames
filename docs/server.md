# The STDGames server

The launcher can take its configs (games, clients, defaults, emulators)
and game metadata (names, descriptions, tags, covers, heroes, screenshots,
trailers)
from an STDGames server. Without one it works local only, as before.

## Address

The address is looked up in this order:

1. `$STDG_SERVER`, read at startup: `STDG_SERVER=https://games.example.org`.
2. The build default, set when building:
   `STDG_SERVER_URL=https://games.example.org cargo build --release`.
   Changing it rebuilds the launcher.
3. None: local only.

`STDG_SERVER=` (set but empty) forces local only, even over a build
default. The address must be `https://` (see [HTTPS](#https)); a trailing
slash is ignored.

See which one is used, and where it came from:

```sh
stdgames server          # server: https://… (from $STDG_SERVER)
stdgames server --ping   # also checks that it answers
stdgames server sync     # copies its configs now, prints what changed
```

## Configs

The server holds the configs a launcher checkout has: `games/` (with their
art and settings files), `clients/`, `defaults/global.toml`,
`defaults/runners/`, `emulators/` and `projects/` (see
[42 projects](#42-projects)). Every `stdgames` command (but
`stdgames server`) and the launcher UI first copy them into
`<data home>/stdgames/server-cache/config/`, same layout:

- only files whose SHA-256 changed are downloaded, and each is checked
  against the server's index before it replaces the old copy;
- files the server no longer lists are deleted from the cache;
- when the server is down, unreachable or has no configs, the cache is
  kept as it is, with a warning: launches work offline.

`STDG_NO_SYNC=1` skips this copy (the UI sets it for the `stdgames` it
runs, having copied them already).

A config is looked up in three places, the first holding it winning:

1. the working dir: a local `games/repo.toml` overrides the server's;
2. the server's cache, when a server is configured;
3. `$STDG_CONFIG_DIR` (a bundle's own configs, for a first run offline).

`examples/…` dirs are never taken from the server: only the working dir
and `$STDG_CONFIG_DIR` hold them.

The server's `defaults/global.toml` tells launchers where the game server
is (`[download] server`) and where its games are shared over sshfs
(`[storage.remote]`), so the server address is the only setting a launcher
needs. The `defaults/global.toml` of this repo is an example for
development.

## 42 projects

The launcher's 42 PROJECTS page lists games made by 42 students: one TOML
file per project in the server's `projects/` dir (or a local `projects/`,
which wins, as configs do). Every field is optional:

```toml
# projects/cub3d-doom.toml
name = "Cub3D Doom"                    # default: the file name
description = "A raycaster in the spirit of the 90s shooters."
authors = ["jdoe", "asmith"]           # 42 logins
campus = "Paris"
year = 2025
tags = ["Raycasting", "C"]
repo = "https://github.com/jdoe/cub3d" # http(s) only: the Source button
cover = "art/cub3d.png"                # 16:9; a URL, or relative to projects/
game = "cub3d-doom"                    # a game config's id: the Play button
```

A project shows Play only when `game` names a game of the library; without
one it is an info card.

## HTTPS

Servers are reached over HTTPS only: the server address and the game
server's (`[download] server`) must start with `https://`. Plain `http://`
is refused, except to this machine (`localhost`, `127.0.0.1`, `::1`) or
when `STDG_ALLOW_HTTP=1` is set.

Certificates are checked against Mozilla's roots. A server with its own CA
(a LAN without a domain) needs that CA trusted too:

```sh
STDG_SERVER_CA=/path/root.crt stdgames server --ping
```

`STDG_SERVER_CA` is a PEM file, which may hold several certificates. It is
used for the server (configs, metadata, images) and, unless
`[download] ca_file` says otherwise, for the game server. A missing or
broken file is an error naming the variable.

### LAN with Caddy

With `tls internal`, Caddy makes its own CA. Copy its root once to each
launcher machine:

```sh
docker compose cp caddy:/data/caddy/pki/authorities/local/root.crt .
STDG_SERVER=https://games.lan STDG_SERVER_CA=$PWD/root.crt stdgames server sync
```

A bundle built with `STDG_SERVER_CA_FILE=root.crt tools/bundle.sh` carries
the CA and trusts it when `STDG_SERVER_CA` is unset;
`STDG_SERVER_URL=https://games.lan` builds the address in too.

## Game metadata

Each value a game's `[metadata]` section leaves out is taken from the
server. With no server configured, missing images come from Steam's public
store assets instead, as before.

The server finds a game by its numeric `app_id` (Steam). Games without one
can give their IGDB id:

```toml
[metadata]
igdb_id = 1234
```

Metadata is asked in the user's language (from `$LC_ALL`, `$LC_MESSAGES`
or `$LANG`, mapped to Steam's language names: `fr_FR` → `french`), English
when Steam has no match.

The launcher UI shows what is cached at once, and asks the server for fresh
metadata in the background.

The game page shows the open game's trailers and screenshots (a viewer with
a strip, and full-window), its short description, and its full description:
Steam's store HTML drawn as headings, paragraphs, lists, pictures and muted
video loops. Pictures are downloaded when the game is opened, into
`<cache>/stdgames/images/`. Videos play in the window through `ffmpeg`, with
sound; Steam trailers are HLS streams, played straight from Steam. A config
can list its own:

```toml
[metadata]
screenshots = ["art/shot-1.jpg"]
movies = ["art/gameplay.webm"]   # any file or URL ffmpeg plays
```

## Metadata cache

Answers are kept under
`<data home>/stdgames/server-cache/metadata/<client>/<id>.<language>.json`
(`<data home>` is `$XDG_DATA_HOME`, else `~/.local/share`). When the server
is down or unreachable, the cached copy is used, so the library still shows
names and art offline. A game the server does not know is not asked for
again for an hour.

The cache does not depend on the address: after switching servers, the old
answers stay until the new server replaces them.
