# Saves and Steam Cloud

Games never write to their own folder. Every write, saves included, goes to
a **profile** in `~/.local/share/stdgames/saves/<game>/<profile>/`. Save
locations come from the
[Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest).

```sh
stdgames saves list --game repo
stdgames saves new --game repo --name speedrun --from default
stdgames saves use --game repo --name speedrun
stdgames saves export --game repo --name speedrun --out sr.tar.gz
```

## Steam Cloud

Sync saves with Steam Cloud, without the Steam client:

```toml
[saves]
steam_cloud = true
```

```sh
stdgames steam login    # once
```

Saves are pulled before a launch and pushed after it. If both sides changed,
the newer one wins and the other is kept in `.steam-cloud-conflicts/`.
