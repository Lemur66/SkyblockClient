# SkyblockClient architecture

Goal: a standalone client that presents Hypixel SkyBlock as its own game.
Target: Minecraft: Java Edition **26.3, protocol 777**, the version Horizon
implements. Hypixel has been moving SkyBlock to the newest Minecraft versions
during 2026.

## Layers

| Layer | Source | Notes |
|---|---|---|
| Protocol, encryption, compression, packets | Horizon (`horizon-protocol`) | Vendored; see `NOTICE.md` |
| Core types, NBT, vanilla math | Horizon (`horizon-core`) | Vendored |
| Chunks, blocks, world state | Horizon (`horizon-world`) | Vendored; used from milestone 3 |
| Movement physics | Horizon (to vendor) | Must stay tick-exact with vanilla |
| Microsoft login, session join | `sb-auth`, adapted from Horizon's launcher | Device-code flow; we never see the password |
| Renderer | **Ours** | wgpu, built for 240 FPS |
| UI, HUD, menus, entities, audio, assets | **Ours** | Original art and sound only |
| SkyBlock layer | **Ours** | Custom screens in place of chest menus |

Vendored crates are kept as close to upstream as possible. Local changes are
listed in `NOTICE.md`.

## Performance target

240 FPS aim, 165 FPS floor, in the busiest SkyBlock hub, on an i7-9700K
(8 cores, no SMT) with an RTX 3090. That is a 4.2 ms frame budget (6.1 ms floor).

- Network, game tick (20 Hz, interpolated) and rendering on separate threads.
- Chunk meshing on worker threads; greedy meshing; compact vertices; large
  shared buffers.
- GPU-driven indirect draws with frustum and occlusion culling.
- Instanced entity rendering.
- No allocation in the frame loop.
- A frame-time benchmark that replays a recorded busy-hub packet trace, run
  on every renderer change.

## Hard rules

- No automation, scripting, macros, bots, or AI-control APIs. Horizon's
  `horizon-bots` and `horizon-mcp` are deliberately not vendored.
- No gameplay-advantage features (X-ray, ESP, radar, auto-anything).
- No Mojang or Hypixel code or assets.
- Develop against local servers. Use a spare account on Hypixel; a short
  session without a ban is not proof of safety, since bans can be delayed.

## Milestones

0. Workspace (done)
1. Horizon protocol vendored; status ping and offline join (done; verified
   against the official 26.3 server: login, configuration, play, keep-alives,
   chat, 0 decode errors over 30 s)
2. Microsoft login and online-mode join (code done and tested against mocks
   and the official server's encryption request; a real sign-in waits on a
   Mojang-approved Azure app ID, see `docs/MICROSOFT_LOGIN.md`)
3. Chunk decoding and the first wgpu renderer, with the frame-time benchmark
4. Physics vendored and wired to input
5. SkyBlock UI layer
