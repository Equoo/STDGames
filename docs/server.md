# The STDGames server

The launcher can take game metadata (names, descriptions, tags, covers,
heroes, screenshots) from an STDGames server. Without one it works
local only, as before.

## Address

The address is looked up in this order:

1. `$STDG_SERVER`, read at startup: `STDG_SERVER=https://games.example.org`.
2. The build default, set when building:
   `STDG_SERVER_URL=https://games.example.org cargo build --release`.
   Changing it rebuilds the launcher.
3. None: local only.

`STDG_SERVER=` (set but empty) forces local only, even over a build
default. The address must start with `http://` or `https://`; a trailing
slash is ignored.

See which one is used, and where it came from:

```sh
stdgames server          # server: https://… (from $STDG_SERVER)
stdgames server --ping   # also checks that it answers
```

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

## Cache

Answers are kept under
`<data home>/stdgames/server-cache/metadata/<client>/<id>.<language>.json`
(`<data home>` is `$XDG_DATA_HOME`, else `~/.local/share`). When the server
is down or unreachable, the cached copy is used, so the library still shows
names and art offline. A game the server does not know is not asked for
again for an hour.

The cache does not depend on the address: after switching servers, the old
answers stay until the new server replaces them.
