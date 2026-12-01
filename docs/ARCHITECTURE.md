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
| Chunk wire format | Horizon (`horizon-protocol::chunk`) | Vendored |
| World state, block table, traces | **Ours** (`sb-world`) | Compact section storage; record/replay sessions |
| Meshing | **Ours** (`sb-mesh`) | Greedy, 8-byte quads, multi-threaded |
| Movement physics | `sb-physics`, on Horizon's `horizon-world` movement modules | Walking, sprinting, sneaking, jumping, falling, stepping; water, lava and swimming; ladders and vines; crawling; jump boost, levitation, slow falling, dolphin's grace; cobwebs, berry bushes, powder snow, slime, soul sand, honey, ice |
| Block shapes and factors | `tools/exporter` (ours), run on the player's game files | See `docs/BLOCK_DATA.md` |
| Microsoft login, session join | `sb-auth`, adapted from Horizon's launcher | Device-code flow; we never see the password |
| Renderer | **Ours** (`sb-render`) | wgpu; vertex pulling, one multi-draw per frame |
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

## Block data

Block-state names and properties come from Mojang's data generator
(`reports/blocks.json`), produced on the player's machine from their own
copy of the game. It is never committed or shipped.

## Measured so far (this container, 4 cores, software GPU)

- Meshing: 39.6 us per section on one thread; a 329-column area (7,896
  sections) in 84 ms on 4 threads. Greedy merging cuts quads 2.4x.
- Upload: 664k quads = 5 MiB of GPU memory.
- Culling: about 40% of sections and 25-30% of quads drawn for a typical view,
  in one `multi_draw_indirect` call.

Frame rates must be measured on real hardware: run the viewer.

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
   (in progress: world state, greedy mesher, renderer and a fly-around viewer
   done; next: block textures/our art, transparency, the live client window,
   and a busy-hub trace for the benchmark)
4. Physics and movement packets (dry land done: tested against the official
   server with allow-flight off — falls, walks, lands, no corrections)
5. Live game window (done: `sb-game`; network thread with the 20 Hz tick,
   mesh workers, render thread interpolating between ticks; tested against
   the official server: join, fall, sprint-walk, turn, collide, with the
   server's position and rotation matching the client's)
6. Block look (done: vanilla outline shapes, plants, translucent glass and
   water), entities (done: tracked and drawn as boxes, invisible ones
   hidden), SkyBlock UI (first version: menus as card grids with coloured
   names and lore tooltips, clicks; HUD with hotbar and chat; commands)
7. Physics gaps (done: fluids and swimming, climbing, poses and crawling,
   effects, slowing blocks; tested against the official server with
   allow-flight off, positions matching and no corrections)
8. Breaking and placing blocks (done: vanilla's mining speed with tools,
   efficiency, haste, fatigue, water and air; creative instant breaks; the
   crosshair target outlined; right click uses blocks and places; tested on
   the official server)
9. Next: textures in our own art style, entity models, Hypixel island
   detection for the chunk cache, attacking entities. Not modelled yet: elytra, riding,
   riptide, bubble columns, honey wall sliding, scaffolding descent, the
   world border, other entities' collision boxes (boats, shulkers)
