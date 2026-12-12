# Architecture

A launch is a **plan**. A *runner* (native, Windows, emulator) builds the
command, then *layers* wrap it, at most one per slot: Sandbox, Runtime,
Compat, SteamApi, Supervision, Tooling.

| Crate | Role |
| --- | --- |
| `stdg-core` | data model and traits, no I/O |
| `stdg-plan` | config cascade and plan validation |
| `stdg-registry` | runner and layer catalog |
| `stdg-exec` | runs the plan: processes, cgroups |
| `stdg-runners-*`, `stdg-layers-*` | the runners and layers |
| `stdg-saves`, `stdg-settings`, `stdg-steamcloud` | saves, presets, Steam Cloud |
| `stdg-depot`, `stdg-download` | download format and client |
| `stdg-launcher`, `stdg-cli`, `stdg-ui` | the API, the `stdgames` binary (CLI, and the UI with no command), the UI |

To see a plan, or get a shell inside it instead of the game:

```sh
stdgames explain --game repo --mode steam
stdgames run --game repo --mode steam --shell
```
