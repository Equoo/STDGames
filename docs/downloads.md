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
