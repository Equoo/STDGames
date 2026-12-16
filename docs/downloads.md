# Downloads

Games can come from a [gamefetch](https://github.com/Equoo/gamefetch)
server instead of a local folder.

```toml
# defaults/global.toml
[download]
server = "https://games.example.org"

# games/repo.toml
install = { game = "repo" }
```

With an [STDGames server](server.md), its `defaults/global.toml` sets
`server` for every launcher. Behind its Caddy, gamefetch is at
`https://<host>/fetch`.

`server` must be `https://` (`http://` only to this machine, or with
`STDG_ALLOW_HTTP=1`). A game server with its own CA needs it trusted:
`ca_file = "/path/root.crt"` (PEM), else `$STDG_SERVER_CA` is used.

There is nothing to log in to: the game server checks the machine's IP address.
One it does not allow gets an error naming the address; give it to the server's
admin (`STDG_ALLOWED_IP` in `deploy/`).

```sh
stdgames install --game repo
stdgames update
```

Launching a game installs or updates it first. Updates only fetch what
changed, and an interrupted download resumes.

## Packages

Files that several games use (Proton, a Steam API emulator, online fixes) are
published like games, and named in configs with `${package.NAME}`:

```toml
# defaults/runners/windows.toml
layers = [
	{ id = "proton", params = { proton_path = "${package.proton-ge9.23}", prefix_path = "${storage.scratch}/prefixes/${game.id}" } },
]

# games/neonwhite.toml: another Proton for this game
layers = [{ id = "proton", params = { proton_path = "${package.proton-ge7.55}" } }]
```

A launch installs or updates the packages its mode uses at the same time as the
game. A new package only downloads what no installed game or package
has, and files identical in two packages are on the disk once (hard links).

The default ones can come before the first launch, while the launcher is idle:

```toml
# defaults/global.toml
[download]
preload = ["proton-ge9.23", "steamemu"]
```

Publish a Proton with `gamefetch publish`, or copy its folder to the import dir
with `rsync -a` and publish it from the admin panel. Don't upload it
from the browser: that loses its links and executable bits. Use GE builds:
Valve's Proton stops on a machine without a Steam client.

Launchers older than this refuse a config using `${package...}` or `preload`:
update them first.

## LAN sharing

Machines on the same network share their installed games, so most of a
download never leaves the room. `stdgames download serve` shares until
stopped. If multicast is blocked, list peers by hand in `[download.lan]`.

## Play from the server

Instead of installing, a game can run straight from the server's disk,
mounted read-only over sshfs:

```toml
# defaults/global.toml
[download]
remote = "remote"
[storage.remote]
candidates = ["/goinfre/${env:USER}/stdgames-remote"]
sshfs = { host = "games.example.org", port = 2222, user = "std" }

# games/repo.toml
install = { game = "repo", remote = true }
```

Like downloads, Gamefs lets allowed IP addresses in without a
key. For another SSH server, add `identity = "~/.ssh/id_ed25519"`.

```sh
stdgames run --game repo --mode steam --remote
```

No sshfs on the machine? `tools/build-sshfs.sh` builds one.
