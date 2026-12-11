# Clients

A client is a program a game needs running first, like Steam, an Epic
launcher or an emulator. A game asks for it with `needs = ["steam"]`. See
`examples/clients/` and `examples/emulators/`.

```sh
stdgames client start steam
stdgames client status
stdgames client stop --all
```

Clients keep running across players by default. With
`stop_after = "session"`, `stdgames session end` stops them.
