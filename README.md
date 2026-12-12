# STDGames launcher

Launch any game on Linux, sandboxed. Native games, Windows games through
Proton/Wine, and ROMs through emulators all run inside a
[Conty](https://github.com/Kron4ek/Conty) container, with their saves kept
apart from the game files.

- **One config per game**, in TOML, layered on shared defaults.
- **Save profiles** with Steam Cloud sync, without the Steam client.
- **Downloads** from your own [gamefetch](https://github.com/Equoo/gamefetch)
  server, shared between machines on the LAN.
- **Play from the server** over sshfs, nothing installed.
- **Configs and metadata from the STDGames server**, over HTTPS, cached for
  offline use; local files still win.

## Quick start

One binary, `stdgames`: with no command it opens the launcher window; with a
command it is the CLI.

```sh
cargo build --release

# Open the launcher
cargo run -p stdg-cli --profile gui

# See what a launch would do, without running it
cargo run -p stdg-cli -- explain --game windows-example --mode desktop

# Launch a game
cargo run -p stdg-cli -- run --game repo --mode steam
```

Game configs live in `games/` (examples in `examples/games/`). The toolchain is
pinned in `rust-toolchain.toml`; `rustup` installs it on first use. A
CLI-only build without Slint: `cargo build -p stdg-cli --no-default-features`.
The game page plays trailers with `ffmpeg` (from `PATH`; sound through
PulseAudio or PipeWire); without it, videos show their still only.

To ship it as one file, `tools/bundle.sh` builds a self-extracting executable
with the UI, Conty and sshfs inside.

## Documentation

- [Architecture](docs/architecture.md): plans, runners, layers and crates
- [Configuration](docs/configuration.md): variables, Conty, Steam API modes
- [Saves and Steam Cloud](docs/saves.md)
- [Clients](docs/clients.md): Steam, Epic, emulators
- [Downloads](docs/downloads.md): installs, LAN sharing, playing over sshfs
- [Server](docs/server.md): the server address, configs, metadata, HTTPS

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

GPL-3.0-only. See [LICENSE](LICENSE).
