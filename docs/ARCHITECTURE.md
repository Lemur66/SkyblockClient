# SkyblockClient architecture

Goal: a from-scratch Minecraft Java client (own repo, not a fork) that presents
Hypixel SkyBlock as its own game. Only the parts that must match vanilla for
server compatibility are kept faithful; everything player-facing is original.

## Faithful to vanilla (parity-critical)
| Crate | Responsibility |
|---|---|
| `sb-protocol` | Wire format, packets, compression, encryption, state machine |
| `sb-auth` (planned) | Microsoft/Xbox/Minecraft login, session join |
| `sb-world` (planned) | Chunk/palette decoding, block & entity state |
| `sb-physics` (planned) | Movement, collision, friction; tick-exact with vanilla |

Parity is verified by recorded-trace tests: replay captured server packets
and inputs, compare resulting positions against expected values.

## Original (free to redesign)
Renderer (wgpu), UI/menus, HUD, audio, assets, SkyBlock layer (custom menus
replacing chest screens, item/skill/collection views).

## Hard rules
- No automation hooks, scripting, macros, or AI control APIs. Ever.
- No gameplay-advantage features (no X-ray, radar, auto-anything).
- No Mojang/Hypixel assets or code copied in; all art/sound original.
- Develop against local/offline servers. Hypixel contact is opt-in and with a
  spare account; a short session without a ban is not proof of safety, since
  anti-cheat bans can be delayed.

## Milestones
0. Workspace + server list ping (done)
1. Offline login, compression, basic play packets (done, mock-server tested)
2. Microsoft auth + encryption
3. Chunk decode + wgpu renderer
4. Physics parity + trace tests
5. SkyBlock UI layer
