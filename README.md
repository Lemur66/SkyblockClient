# SkyblockClient

A standalone Rust client that presents Hypixel SkyBlock as its own game.
It speaks Minecraft: Java Edition 26.3 (protocol 777) using Horizon's
networking code, and replaces everything the player sees (renderer, UI,
entities, menus) with its own.

Status: early. The command-line client can ping a server and join an
offline-mode test server. See `docs/ARCHITECTURE.md`.

```bash
cargo run --profile fast -p sb-client -- status mc.example.net
cargo run --profile fast -p sb-client -- join-offline 127.0.0.1 SkyblockDev 15
```

Run tests with an optimized profile:

```bash
cargo test --profile fast --workspace
```

License: LGPL-3.0-or-later. Contains code from Horizon; see `NOTICE.md`.
