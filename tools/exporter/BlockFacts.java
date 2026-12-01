// SkyblockClient block-facts exporter.
//
// Runs against the player's own Minecraft: Java Edition server jar and writes
// what the client needs to know about every block state, as vanilla computes
// it: collision and outline shapes (no-context), whether it hides neighbouring
// faces, whether it holds a fluid, its friction/speed/jump factors and bounce
// restitution, its hardness, whether it needs the right tool, and whether
// right-clicking it does something; the attribute registry with the player's
// base values; and every item's block (if it places one) and default tool rules.
//
// Build and run (see docs/BLOCK_DATA.md):
//   javac -cp <server jar>:<libraries> -d out BlockFacts.java
//   java -cp out:<server jar>:<libraries> BlockFacts block_facts.json
//
// Copyright the SkyblockClient contributors. LGPL-3.0-or-later.

import java.io.BufferedWriter;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.ai.attributes.Attribute;
import net.minecraft.world.entity.ai.attributes.AttributeSupplier;
import net.minecraft.world.entity.ai.attributes.DefaultAttributes;
import net.minecraft.world.entity.ai.attributes.RangedAttribute;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.shapes.CollisionContext;
import net.minecraft.world.phys.shapes.VoxelShape;

public final class BlockFacts {
    private static final Map<String, Integer> SHAPES = new HashMap<>();
    private static final List<String> SHAPE_LIST = new ArrayList<>();

    /** A shape's boxes as JSON, interned: returns its index. */
    private static int shape(VoxelShape shape) {
        StringBuilder b = new StringBuilder("[");
        boolean first = true;
        for (AABB box : shape.toAabbs()) {
            if (!first) b.append(',');
            first = false;
            b.append('[').append(box.minX).append(',').append(box.minY).append(',').append(box.minZ)
                .append(',').append(box.maxX).append(',').append(box.maxY).append(',').append(box.maxZ).append(']');
        }
        String json = b.append(']').toString();
        return SHAPES.computeIfAbsent(json, k -> {
            SHAPE_LIST.add(k);
            return SHAPE_LIST.size() - 1;
        });
    }

    /** Whether the block's class handles right clicks (overrides useWithoutItem or useItemOn). */
    private static boolean interactive(Block block) {
        for (Class<?> c = block.getClass(); c != null && c != net.minecraft.world.level.block.state.BlockBehaviour.class; c = c.getSuperclass()) {
            for (java.lang.reflect.Method m : c.getDeclaredMethods()) {
                if (m.getName().equals("useWithoutItem") || m.getName().equals("useItemOn")) return true;
            }
        }
        return false;
    }

    /** Every item's default components, built as Mojang's RegistryComponentsReport builds them. */
    private static final Map<Object, net.minecraft.core.component.DataComponentMap> ITEM_COMPONENTS = new HashMap<>();

    private static void buildItemComponents() {
        var lookup = net.minecraft.data.registries.VanillaRegistries.createReloadableLookup(
            net.minecraft.data.registries.VanillaRegistries.createWorldLookup());
        for (var pending : BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(lookup)) {
            pending.forEach((holder, map) -> ITEM_COMPONENTS.put(holder.value(), map));
        }
    }

    /** An item's default `tool` component as JSON, or null. */
    private static String tool(net.minecraft.world.item.Item item) {
        var components = ITEM_COMPONENTS.get(item);
        net.minecraft.world.item.component.Tool tool = components == null ? null : components.get(net.minecraft.core.component.DataComponents.TOOL);
        if (tool == null) return "null";
        StringBuilder b = new StringBuilder("{\"rules\":[");
        int i = 0;
        for (net.minecraft.world.item.component.Tool.Rule rule : tool.rules()) {
            if (i++ > 0) b.append(',');
            b.append('[');
            var tag = rule.blocks().unwrapKey();
            if (tag.isPresent()) {
                b.append("\"#").append(tag.get().location()).append('"');
            } else {
                b.append('[');
                int j = 0;
                for (Holder<Block> h : rule.blocks()) {
                    if (j++ > 0) b.append(',');
                    b.append('"').append(BuiltInRegistries.BLOCK.getKey(h.value())).append('"');
                }
                b.append(']');
            }
            b.append(',').append(rule.speed().map(String::valueOf).orElse("null"));
            b.append(',').append(rule.correctForDrops().map(String::valueOf).orElse("null")).append(']');
        }
        b.append("],\"default\":").append(tool.defaultMiningSpeed());
        b.append(",\"creative\":").append(tool.canDestroyBlocksInCreative()).append('}');
        return b.toString();
    }

    public static void main(String[] args) throws IOException {
        if (args.length != 1) {
            System.err.println("usage: BlockFacts <out.json>");
            System.exit(2);
        }
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        int count = Block.BLOCK_STATE_REGISTRY.size();
        StringBuilder states = new StringBuilder();
        StringBuilder breaking = new StringBuilder();
        for (int id = 0; id < count; id++) {
            BlockState s = Block.BLOCK_STATE_REGISTRY.byId(id);
            if (s == null) throw new IllegalStateException("no block state " + id);
            Block block = s.getBlock();
            int collision = shape(s.getCollisionShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, CollisionContext.empty()));
            int outline = shape(s.getShape(EmptyBlockGetter.INSTANCE, BlockPos.ZERO));
            int flags = (s.isAir() ? 1 : 0)
                | (s.canOcclude() ? 2 : 0)
                | (!s.getFluidState().isEmpty() ? 4 : 0)
                | (s.isSolidRender() ? 8 : 0)
                | (block instanceof net.minecraft.world.level.block.IceBlock ? 16 : 0);
            // isFaceSturdy(FULL) per Direction ordinal (down, up, north, south, west, east).
            int sturdy = 0;
            for (net.minecraft.core.Direction d : net.minecraft.core.Direction.values()) {
                if (s.isFaceSturdy(EmptyBlockGetter.INSTANCE, BlockPos.ZERO, d)) sturdy |= 1 << d.ordinal();
            }
            if (id > 0) states.append(",\n");
            states.append('[').append(collision).append(',').append(outline).append(',').append(flags)
                .append(',').append(block.getFriction()).append(',').append(block.getSpeedFactor())
                .append(',').append(block.getJumpFactor()).append(',').append(block.getBounceRestitution())
                .append(',').append(sturdy).append(']');
            if (id > 0) breaking.append(',');
            breaking.append('[').append(s.getDestroySpeed(EmptyBlockGetter.INSTANCE, BlockPos.ZERO))
                .append(',').append(s.requiresCorrectToolForDrops() ? 1 : 0)
                .append(',').append(interactive(block) ? 1 : 0).append(']');
        }
        // The attribute registry in network id order, with the player's base
        // value for each attribute it has (UpdateAttributes names attributes
        // by these ids).
        StringBuilder attributes = new StringBuilder();
        AttributeSupplier player = DefaultAttributes.getSupplier(EntityTypes.PLAYER);
        int n = 0;
        for (Attribute a : BuiltInRegistries.ATTRIBUTE) {
            Holder<Attribute> holder = BuiltInRegistries.ATTRIBUTE.wrapAsHolder(a);
            int id = BuiltInRegistries.ATTRIBUTE.getId(a);
            double min = a instanceof RangedAttribute r ? r.getMinValue() : -Double.MAX_VALUE;
            double max = a instanceof RangedAttribute r ? r.getMaxValue() : Double.MAX_VALUE;
            String base = player.hasAttribute(holder) ? Double.toString(player.getBaseValue(holder)) : "null";
            if (n++ > 0) attributes.append(",\n");
            attributes.append("[").append(id).append(",\"").append(BuiltInRegistries.ATTRIBUTE.getKey(a))
                .append("\",").append(a.getDefaultValue()).append(',').append(min).append(',').append(max)
                .append(',').append(base).append(']');
        }
        // Entity types in network id order with their dimensions.
        StringBuilder entities = new StringBuilder();
        int e = 0;
        for (EntityType<?> type : BuiltInRegistries.ENTITY_TYPE) {
            if (e++ > 0) entities.append(",\n");
            entities.append('[').append(BuiltInRegistries.ENTITY_TYPE.getId(type)).append(",\"")
                .append(BuiltInRegistries.ENTITY_TYPE.getKey(type)).append("\",").append(type.getWidth())
                .append(',').append(type.getHeight()).append(']');
        }
        // Items in network id order (menus name plain items by these).
        buildItemComponents();
        StringBuilder items = new StringBuilder();
        int it = 0;
        for (net.minecraft.world.item.Item item : BuiltInRegistries.ITEM) {
            if (it++ > 0) items.append(',');
            String placed = item instanceof net.minecraft.world.item.BlockItem bi
                ? "\"" + BuiltInRegistries.BLOCK.getKey(bi.getBlock()) + "\"" : "null";
            items.append("\n[").append(BuiltInRegistries.ITEM.getId(item)).append(",\"")
                .append(BuiltInRegistries.ITEM.getKey(item)).append("\",").append(placed)
                .append(',').append(tool(item)).append(']');
        }
        // Mob effects in network id order (the effect packets name them by id).
        StringBuilder effects = new StringBuilder();
        int ef = 0;
        for (net.minecraft.world.effect.MobEffect effect : BuiltInRegistries.MOB_EFFECT) {
            if (ef++ > 0) effects.append(',');
            effects.append('[').append(BuiltInRegistries.MOB_EFFECT.getId(effect)).append(",\"")
                .append(BuiltInRegistries.MOB_EFFECT.getKey(effect)).append("\"]");
        }
        try (BufferedWriter w = Files.newBufferedWriter(Path.of(args[0]), StandardCharsets.UTF_8)) {
            w.write("{\"format\":1,\"version\":\"");
            w.write(SharedConstants.getCurrentVersion().name());
            w.write("\",\n\"state_fields\":[\"collision\",\"outline\",\"flags\",\"friction\",\"speed\",\"jump\",\"bounce\",\"sturdy\"],");
            w.write("\n\"flags\":{\"air\":1,\"occludes\":2,\"fluid\":4,\"solid_render\":8,\"ice\":16},\n\"shapes\":[\n");
            w.write(String.join(",\n", SHAPE_LIST));
            w.write("],\n\"attribute_fields\":[\"id\",\"name\",\"default\",\"min\",\"max\",\"player_base\"],");
            w.write("\n\"attributes\":[\n");
            w.write(attributes.toString());
            w.write("],\n\"entity_fields\":[\"id\",\"name\",\"width\",\"height\"],\n\"entities\":[\n");
            w.write(entities.toString());
            w.write("],\n\"effects\":[");
            w.write(effects.toString());
            w.write("],\n\"item_fields\":[\"id\",\"name\",\"places\",\"tool\"],\n\"items\":[");
            w.write(items.toString());
            w.write("],\n\"breaking_fields\":[\"hardness\",\"needs_tool\",\"interactive\"],\n\"breaking\":[");
            w.write(breaking.toString());
            w.write("],\n\"states\":[\n");
            w.write(states.toString());
            w.write("]}\n");
        }
        System.out.println("wrote " + count + " states, " + SHAPE_LIST.size() + " distinct shapes to " + args[0]);
        System.exit(0);
    }
}
