# Configuration

Game configs live in `games/` (examples in `examples/games/`). The examples
(`examples/games/`, `examples/library/`, `examples/clients/`,
`examples/emulators/`) are only a fallback: they are ignored as soon as the
matching real dir (`games/`, `clients/`, `emulators/`) holds a `.toml` in the
working dir, the server's config cache or `$STDG_CONFIG_DIR`. Each one is
layered on top of `defaults/global.toml` and `defaults/runners/<runner>.toml`,
then the chosen mode applies last.

These files are looked up in the working dir first, then in the configs
copied from the [STDGames server](server.md#configs) when one is
configured, then in `$STDG_CONFIG_DIR`. A local file overrides the
server's.

Strings can use variables:

```toml
prefix_path = "~/.local/share/stdgames/prefixes/${game.id}"
```

`${env:NAME}`, `${game.id}`, `${game.root}`, `${mode.id}`, `${runner.id}`,
`${storage.NAME}`, and `${package.NAME}` for a [package](downloads.md#packages)
of the game server.
Write `$$` for a literal `$`.

## Steam API

| Layer | What it does |
| --- | --- |
| `steamapi-native` | nothing, the real Steam API |
| `steamapi-emu` | replaces the Steam API library with an emulator |
| `steamapi-onlinefix` | lays a fix folder over the game (`overlay_dir`), above one shared by games (`common_dir`) |

## Conty without setuid FUSE

If `fusermount3` isn't setuid root, Conty runs in a user namespace. Force it
with `STDG_CONTY_USERNS=1` or `0`. On the Nvidia driver this needs a Conty
patched with `../container/patch-conty.sh`.
