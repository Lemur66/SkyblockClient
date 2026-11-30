# SkyblockClient

A standalone Rust client that presents Hypixel SkyBlock as its own game.
It speaks Minecraft: Java Edition 26.3 (protocol 777) using Horizon's
networking code, and replaces everything the player sees (renderer, UI,
entities, menus) with its own.

Status: early. The command-line client can ping a server, join an
offline-mode test server, and sign in with a Microsoft account to join an
online-mode server. See `docs/ARCHITECTURE.md`.

```bash
cargo run --profile fast -p sb-client -- status mc.example.net
```

```bash
cargo run --profile fast -p sb-client -- join-offline 127.0.0.1 SkyblockDev 15
```

```bash
cargo run --profile fast -p sb-client -- join 127.0.0.1 15
```

`join` signs in with SkyblockClient's own Azure app, which works once Mojang
approves it. Forks must register their own: see `docs/MICROSOFT_LOGIN.md`.

### Viewer

Fly around a recorded world with our renderer; the title bar shows FPS:

```bash
cargo run --profile fast -p sb-client -- world 127.0.0.1 Recorder blocks.json 40 --record terrain.sbtrace
```

```bash
cargo run --profile fast -p sb-render --example viewer -- blocks.json terrain.sbtrace
```

`blocks.json` is `reports/blocks.json` from Mojang's data generator, run on
the official 26.3 server jar:

```bash
java -DbundlerMainClass=net.minecraft.data.Main -jar server.jar --reports --output generated
```

Run tests with an optimized profile:

```bash
cargo test --profile fast --workspace
```

License: LGPL-3.0-or-later. Contains code from Horizon; see `NOTICE.md`.
