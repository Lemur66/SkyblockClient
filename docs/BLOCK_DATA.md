# Block data

The client needs two files describing Minecraft's blocks. Both are produced
on the player's machine from their own copy of the game (the official 26.3
server jar) and are never committed or shipped.

| File | Made by | Holds |
|---|---|---|
| `blocks.json` | Mojang's data generator | every block state's id, block name and properties |
| `block_facts.json` | `tools/exporter/BlockFacts.java` | collision and outline shapes, occlusion, fluid flag, friction, speed, jump and bounce factors; hardness, whether a block needs the right tool and whether it reacts to right clicks; the attribute registry with the player's base values; items with the block each places and its default tool rules |

## Making them

With Java 25 (a JDK, for `javac`) and the server jar:

```bash
java -DbundlerMainClass=net.minecraft.data.Main -jar server.jar --reports --output generated
```

That writes `generated/reports/blocks.json`, and unpacks the real server jar
and its libraries into `versions/` and `libraries/`. Then:

```bash
CP="versions/26.3/server-26.3.jar:$(find libraries -name '*.jar' | tr '\n' ':')"
```

```bash
javac -proc:none -cp "$CP" -d exporter-classes tools/exporter/BlockFacts.java
```

```bash
java -cp "exporter-classes:$CP" BlockFacts block_facts.json
```

`block_facts.json` must come from the same version as `blocks.json`; the
client checks that the state counts match.

## Why export instead of guessing

Exact movement needs exact shapes and factors: a slab is half a block, a
fence 1.5 blocks tall, soul sand 0.875 tall with speed 0.4, ice friction
0.98, honey jump 0.5, slime bounce 1.0, beds 0.75. The player's base
movement speed is `0.10000000149011612` (vanilla's float 0.1 widened), not
0.1. Any difference here is a difference the server's anticheat can see.
