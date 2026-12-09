# Demo library

Game configs for trying the launcher UI without a real install:

```sh
cargo run -p stdg-gui -- --games-dir examples/library
```

They are regular runtime configs plus a `[metadata]` section (name, short
description, tags), which the runtime ignores. Images come from Steam's public
store assets through `app_id`; the ROM games have none, to show placeholders.
The roots point to games that are not installed, so launching fails.
