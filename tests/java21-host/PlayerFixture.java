import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import javax.tools.ToolProvider;

final class PlayerFixture {
    private static native boolean checkPlayer(int stage, double fallDistance);

    static void run(Path output, String version) throws Exception {
        boolean legacy = version.equals("1.21");
        Path root = output.resolve(version);
        Path classes = Files.createDirectories(root.resolve("classes"));
        var args = new ArrayList<>(java.util.List.of("-d", classes.toString()));
        for (var fixture : SOURCES.entrySet()) {
            Path file = root.resolve(fixture.getKey() + ".java");
            Files.createDirectories(file.getParent());
            Files.writeString(file, fixture.getValue()
                    .replace("__FALL__", legacy ? "float fallDistance = 1.25f" : "double fallDistance = 1.234567890123")
                    .replace("__NAME__", legacy ? "getName" : "name"));
            args.add(file.toString());
        }
        if (ToolProvider.getSystemJavaCompiler().run(null, null, null, args.toArray(String[]::new)) != 0) {
            throw new AssertionError("Cannot compile player fixture");
        }
        Files.writeString(classes.resolve("version.json"), "{\"id\":\"" + version + "\"}");
        double distance = legacy ? 1.25 : 1.234567890123;
        try (var loader = new URLClassLoader(new URL[]{classes.toUri().toURL()}, PlayerFixture.class.getClassLoader());
             ExecutorService render = Executors.newSingleThreadExecutor(job -> {
                 var thread = new Thread(job, "Render thread");
                 thread.setContextClassLoader(loader);
                 return thread;
             })) {
            Class<?> client = loader.loadClass("net.minecraft.client.Minecraft");
            var stageMethod = client.getMethod("stage", ExecutorService.class, int.class);
            var verifyMethod = client.getMethod("verify", int.class);
            for (int stage = 0; stage <= 3; stage++) {
                int scenario = stage;
                render.submit(() -> stageMethod.invoke(null, render, scenario)).get();
                check(checkPlayer(stage, distance), version, stage);
                render.submit(() -> verifyMethod.invoke(null, scenario)).get();
            }
            check(render.submit(() -> checkPlayer(4, distance)).get(), version, 4);
        }
        System.out.println(version + " local player fixture OK");
    }

    private static void check(boolean condition, String version, int stage) {
        if (!condition) throw new AssertionError(version + " local player stage " + stage);
    }

    private static final Map<String, String> SOURCES = Map.ofEntries(
        Map.entry("net/minecraftforge/fml/loading/FMLLoader", """
            package net.minecraftforge.fml.loading;
            public class FMLLoader {}
            """),
        Map.entry("net/minecraft/util/thread/BlockableEventLoop", """
            package net.minecraft.util.thread;
            import java.util.concurrent.ExecutorService;
            public class BlockableEventLoop {
                protected Thread thread;
                protected ExecutorService executor;
                public boolean isSameThread() { return Thread.currentThread() == thread; }
                public void execute(Runnable job) { executor.execute(job); }
            }
            """),
        Map.entry("net/minecraft/client/Minecraft", """
            package net.minecraft.client;
            import java.util.concurrent.ExecutorService;
            import net.minecraft.client.multiplayer.*;
            import net.minecraft.client.player.LocalPlayer;
            import net.minecraft.util.thread.BlockableEventLoop;
            public class Minecraft extends BlockableEventLoop {
                private static final Minecraft INSTANCE = new Minecraft();
                public LocalPlayer player;
                public ClientLevel level;
                public final MultiPlayerGameMode gameMode = new MultiPlayerGameMode();
                public final MouseHandler mouseHandler = new MouseHandler();
                public final Options options = new Options();
                public static Minecraft getInstance() { return INSTANCE; }
                public static void onGameThread() {
                    if (!INSTANCE.isSameThread()) throw new AssertionError("wrong thread");
                }
                public static void stage(ExecutorService executor, int stage) {
                    INSTANCE.thread = Thread.currentThread();
                    INSTANCE.executor = executor;
                    INSTANCE.player = stage == 1 ? null : new LocalPlayer();
                    INSTANCE.level = stage == 0 ? null : new ClientLevel();
                    if (stage == 3) INSTANCE.player.health = 0.0f;
                }
                public static void verify(int stage) {
                    var player = INSTANCE.player;
                    if (stage == 2 && (player.yRot != 115 || player.xRot != 90
                            || player.yRotO != 100 || player.xRotO != 30
                            || INSTANCE.mouseHandler.accumulatedDX != 9
                            || INSTANCE.mouseHandler.accumulatedDY != 7
                            || INSTANCE.mouseHandler.turns != 1
                            || INSTANCE.options.keyShift.down || player.respawned)) {
                        throw new AssertionError("incorrect mutation or lost queued mouse input");
                    }
                    if (stage == 3 && !player.respawned) throw new AssertionError("respawn not called");
                }
            }
            """),
        Map.entry("net/minecraft/client/MouseHandler", """
            package net.minecraft.client;
            public class MouseHandler {
                double accumulatedDX = 9, accumulatedDY = 7;
                int turns;
                private void turnPlayer(double elapsed) {
                    Minecraft.onGameThread();
                    var player = Minecraft.getInstance().player;
                    if (player.yRotO != 100 || player.xRotO != 30) throw new AssertionError("previous rotation");
                    player.yRot += (float) accumulatedDX * 1.5f;
                    player.xRot = Math.clamp(player.xRot - (float) accumulatedDY * 1.5f, -90, 90);
                    turns++;
                }
            }
            """),
        Map.entry("net/minecraft/client/Options", """
            package net.minecraft.client;
            public class Options {
                public final KeyMapping keyShift = new KeyMapping() {
                    @Override public void setDown(boolean pressed) {
                        if (pressed) super.setDown(!down);
                    }
                };
            }
            """),
        Map.entry("net/minecraft/client/KeyMapping", """
            package net.minecraft.client;
            public class KeyMapping {
                public boolean down;
                public void setDown(boolean pressed) { Minecraft.onGameThread(); down = pressed; }
            }
            """),
        Map.entry("net/minecraft/client/player/LocalPlayer", """
            package net.minecraft.client.player;
            import net.minecraft.client.Minecraft;
            import net.minecraft.world.entity.player.Player;
            public class LocalPlayer extends Player {
                public boolean respawned;
                @Override public void setSprinting(boolean value) { Minecraft.onGameThread(); sprinting = value; }
                public void respawn() { Minecraft.onGameThread(); respawned = true; }
            }
            """),
        Map.entry("net/minecraft/client/multiplayer/ClientLevel", """
            package net.minecraft.client.multiplayer;
            public class ClientLevel {}
            """),
        Map.entry("net/minecraft/client/multiplayer/MultiPlayerGameMode", """
            package net.minecraft.client.multiplayer;
            import net.minecraft.world.level.GameType;
            public class MultiPlayerGameMode {
                public GameType getPlayerMode() { return GameType.CREATIVE; }
            }
            """),
        Map.entry("net/minecraft/world/level/GameType", """
            package net.minecraft.world.level;
            public enum GameType { SURVIVAL, CREATIVE, ADVENTURE, SPECTATOR }
            """),
        Map.entry("net/minecraft/world/entity/Entity", """
            package net.minecraft.world.entity;
            import java.util.UUID;
            import net.minecraft.client.Minecraft;
            import net.minecraft.network.chat.Component;
            import net.minecraft.world.phys.*;
            public class Entity {
                public double xo = 1, yo = 2, zo = 3;
                public float yRot, xRot, yRotO, xRotO;
                public __FALL__;
                public int tickCount = 42;
                protected boolean sprinting;
                private boolean grounded;
                private Vec3 position = new Vec3(4, 5, 6), velocity = new Vec3(0, 0, 0);
                public int getId() { Minecraft.onGameThread(); return 57; }
                public UUID getUUID() { return new UUID(0xabcdefL, -1); }
                public EntityType getType() { return new EntityType(); }
                public double getX() { return position.x; }
                public double getY() { return position.y; }
                public double getZ() { return position.z; }
                public float getYRot() { return yRot; }
                public float getXRot() { return xRot; }
                public Vec3 getDeltaMovement() { return velocity; }
                public void setDeltaMovement(double x, double y, double z) {
                    Minecraft.onGameThread(); velocity = new Vec3(x, y, z);
                }
                public void setPos(double x, double y, double z) {
                    Minecraft.onGameThread(); position = new Vec3(x, y, z);
                }
                public void setOnGround(boolean flag) { Minecraft.onGameThread(); grounded = flag; }
                public boolean onGround() { return grounded; }
                public boolean isAlive() { return true; }
                public boolean isShiftKeyDown() { return Minecraft.getInstance().options.keyShift.down; }
                public void setSprinting(boolean flag) { throw new AssertionError("expected LocalPlayer override"); }
                public boolean isSprinting() { return sprinting; }
                public boolean isSwimming() { return true; }
                public boolean isInvisible() { return false; }
                public boolean isCurrentlyGlowing() { return true; }
                public AABB getBoundingBox() { return new AABB(); }
                public float getEyeHeight() { return 1.6f; }
                public Component getCustomName() { return new Component(); }
                public Entity getVehicle() { return null; }
            }
            """),
        Map.entry("net/minecraft/world/entity/EntityType", """
            package net.minecraft.world.entity;
            public class EntityType {
                public String getDescriptionId() { return "entity.minecraft.player"; }
            }
            """),
        Map.entry("net/minecraft/world/entity/LivingEntity", """
            package net.minecraft.world.entity;
            import net.minecraft.world.item.ItemStack;
            public class LivingEntity extends Entity {
                public float health = 17.0f;
                public int hurtTime = 4;
                @Override public boolean isAlive() { return health > 0; }
                public float getHealth() { return health; }
                public float getMaxHealth() { return 20.0f; }
                public float getAbsorptionAmount() { return 2.0f; }
                public boolean isFallFlying() { return false; }
                public boolean isUsingItem() { return true; }
                public int getUseItemRemainingTicks() { return 7; }
                public ItemStack getItemBySlot(EquipmentSlot slot) {
                    return new ItemStack(slot == EquipmentSlot.MAINHAND ? 1 : slot == EquipmentSlot.FEET ? 2 : 0);
                }
            }
            """),
        Map.entry("net/minecraft/world/entity/EquipmentSlot", """
            package net.minecraft.world.entity;
            public enum EquipmentSlot { MAINHAND, OFFHAND, FEET, LEGS, CHEST, HEAD }
            """),
        Map.entry("net/minecraft/world/entity/player/Player", """
            package net.minecraft.world.entity.player;
            import com.mojang.authlib.GameProfile;
            import net.minecraft.world.food.FoodData;
            public class Player extends net.minecraft.world.entity.LivingEntity {
                public GameProfile getGameProfile() { return new GameProfile(); }
                public FoodData getFoodData() { return new FoodData(); }
                public Abilities getAbilities() { return new Abilities(); }
                public float getAttackStrengthScale(float partialTick) { return 0.625f + partialTick; }
            }
            """),
        Map.entry("net/minecraft/world/entity/player/Abilities", """
            package net.minecraft.world.entity.player;
            public class Abilities { public boolean flying = true, mayfly = true, instabuild = false; }
            """),
        Map.entry("net/minecraft/world/food/FoodData", """
            package net.minecraft.world.food;
            public class FoodData {
                public int getFoodLevel() { return 19; }
                public float getSaturationLevel() { return 3.5f; }
            }
            """),
        Map.entry("com/mojang/authlib/GameProfile", """
            package com.mojang.authlib;
            public class GameProfile { public String __NAME__() { return "FixturePlayer"; } }
            """),
        Map.entry("net/minecraft/network/chat/Component", """
            package net.minecraft.network.chat;
            public class Component { public String getString() { return "Équipement"; } }
            """),
        Map.entry("net/minecraft/world/phys/Vec3", """
            package net.minecraft.world.phys;
            public class Vec3 {
                public final double x, y, z;
                public Vec3(double x, double y, double z) { this.x = x; this.y = y; this.z = z; }
            }
            """),
        Map.entry("net/minecraft/world/phys/AABB", """
            package net.minecraft.world.phys;
            public class AABB {
                public final double minX = 1, minY = 2, minZ = 3, maxX = 4, maxY = 5, maxZ = 6;
            }
            """),
        Map.entry("net/minecraft/world/item/Item", """
            package net.minecraft.world.item;
            public class Item {
                public String getDescriptionId() { return "item.minecraft.diamond_sword"; }
            }
            """),
        Map.entry("net/minecraft/world/item/ItemStack", """
            package net.minecraft.world.item;
            import net.minecraft.world.item.enchantment.ItemEnchantments;
            public class ItemStack {
                private final int count;
                public ItemStack(int count) { this.count = count; }
                public boolean isEmpty() { return count == 0; }
                public int getCount() { return count; }
                public int getDamageValue() { return 4; }
                public int getMaxDamage() { return 1561; }
                public Item getItem() { return new Item(); }
                public ItemEnchantments getEnchantments() { return new ItemEnchantments(); }
            }
            """),
        Map.entry("net/minecraft/world/item/enchantment/ItemEnchantments", """
            package net.minecraft.world.item.enchantment;
            import java.util.*;
            import net.minecraft.core.Holder;
            public class ItemEnchantments {
                public static class Entry extends AbstractMap.SimpleImmutableEntry<Holder, Integer> {
                    Entry() { super(new Holder(), 3); }
                    public int getIntValue() { return getValue(); }
                }
                public Set<Entry> entrySet() { return Set.of(new Entry()); }
            }
            """),
        Map.entry("net/minecraft/core/Holder", """
            package net.minecraft.core;
            public class Holder {
                public String getRegisteredName() { return "minecraft:sharpness"; }
            }
            """)
    );
}
