# Notice

SkyblockClient is licensed under the **GNU Lesser General Public License,
version 3 or later** (`LICENSE`, which builds on `LICENSES/GPL-3.0.txt`).

## Code from Horizon

These crates are copied from [Horizon](https://github.com/horizon-rust/horizon),
the Rust reimplementation of Minecraft: Java Edition, taken from its `main`
branch on 2026-11-30 (Minecraft 26.3, protocol 777):

- `crates/horizon-assets`
- `crates/horizon-core`
- `crates/horizon-guest-stack`
- `crates/horizon-mod-runtime`
- `crates/horizon-protocol`
- `crates/horizon-threads`
- `crates/horizon-world`

Copyright the Horizon Team and its contributors. Horizon's original work is
under the LGPL-3.0-or-later; code merged before its license change is also
available under the MIT license (`LICENSES/MIT.txt`). These crates keep their
upstream names so changes can be compared with and pulled from upstream. Any
change made here to them is listed in this file's "Local changes" section and
stays under the LGPL.

`crates/sb-auth/src/lib.rs` is adapted from Horizon's `launcher/src/account.rs`
(the Microsoft, Xbox Live and Minecraft services sign-in) and
`crates/horizon-client-render/src/auth.rs` (the session join), under the same
license.

`crates/sb-physics/src/input.rs`, `sprint.rs` and `sync.rs` are ported from
Horizon's `horizon-client-input/src/input.rs`, `horizon-client/src/sprint.rs`
and `horizon-client/src/player_sync.rs`; `player.rs` drives `horizon-world`'s
movement modules the way Horizon's `horizon-client/src/motion.rs` does, under
the same license.

Horizon's third-party notices are reproduced in `THIRD_PARTY_NOTICES.md`.

### Local changes

- 2026-11-30, `crates/horizon-guest-stack/src/lib.rs`: the test
  `audited_guest_workers_use_the_stack_policy` skips the `horizon-client`
  source files it audits when they are absent, since that crate is not
  vendored. Its checks on the vendored `horizon-threads` files are unchanged.

## Not included

No Minecraft code or assets are in this repository. Minecraft is a trademark
of Mojang Synergies AB. This project is not affiliated with or approved by
Mojang, Microsoft, or Hypixel.
