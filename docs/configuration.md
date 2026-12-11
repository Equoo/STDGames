# Configuration

Game configs live in `games/` (examples in `examples/games/`). Each one is
layered on top of `defaults/global.toml` and `defaults/runners/<runner>.toml`,
then the chosen mode applies last.

Strings can use variables:

```toml
prefix_path = "~/.local/share/stdgames/prefixes/${game.id}"
```

`${env:NAME}`, `${game.id}`, `${game.root}`, `${mode.id}`, `${runner.id}`.
Write `$$` for a literal `$`.

## Steam API

| Layer | What it does |
| --- | --- |
| `steamapi-native` | nothing, the real Steam API |
| `steamapi-emu` | replaces the Steam API library with an emulator |
| `steamapi-onlinefix` | lays a fix folder over the game (`overlay_dir`) |

## Conty without setuid FUSE

If `fusermount3` isn't setuid root, Conty runs in a user namespace. Force it
with `STDG_CONTY_USERNS=1` or `0`. On the Nvidia driver this needs a Conty
patched with `../container/patch-conty.sh`.
