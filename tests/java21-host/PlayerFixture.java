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
    private static native boolean checkWorld(int stage);
    private static native boolean checkInventory(int stage);
    private static native boolean checkActions(boolean inWorld);
    private static native boolean checkTiming(Class<?> client);
    private static native boolean checkDisconnect();

    static void run(Path output, String version) throws Exception {
        boolean legacy = version.equals("1.21");
        String locationClass = legacy ? "ResourceLocation" : "Identifier";
        Path root = output.resolve(version);
        Path classes = Files.createDirectories(root.resolve("classes"));
        var args = new ArrayList<>(java.util.List.of("-d", classes.toString()));
        for (var fixture : SOURCES.entrySet()) {
            Path file = root.resolve(fixture.getKey().replace("__RESOURCE__", locationClass) + ".java");
            Files.createDirectories(file.getParent());
            Files.writeString(file, fixture.getValue()
                    .replace("__FALL__", legacy ? "float fallDistance = 1.25f" : "double fallDistance = 1.234567890123")
                    .replace("__LOCATION__", legacy ? "location" : "identifier")
                    .replace("__TIMER__", legacy ? "timer" : "deltaTracker")
                    .replace("__FOV__", legacy ? "double" : "float")
                    .replace("__CAMERA_POS__", legacy ? "getPosition" : "position")
                    .replace("__CAMERA_YAW__", legacy ? "getYRot" : "yRot")
                    .replace("__CAMERA_PITCH__", legacy ? "getXRot" : "xRot")
                    .replace("__WINDOW__", legacy ? "getWindow" : "handle")
                    .replace("__RESOURCE__", locationClass)
                    .replace("__ID__", legacy ? "getId" : "id")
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
            var worldStage = client.getMethod("worldStage", int.class);
            for (int stage = 0; stage <= 8; stage++) {
                int scenario = stage;
                render.submit(() -> worldStage.invoke(null, scenario)).get();
                boolean passed = stage == 4
                        ? render.submit(() -> checkWorld(scenario)).get()
                        : checkWorld(stage);
                if (!passed) throw new AssertionError(version + " world stage " + stage);
            }
            var inventoryStage = client.getMethod("inventoryStage", int.class);
            var verifyInventory = client.getMethod("verifyInventory", int.class);
            for (int stage = 0; stage <= 6; stage++) {
                int scenario = stage;
                render.submit(() -> inventoryStage.invoke(null, scenario)).get();
                boolean passed = stage == 5
                        ? render.submit(() -> checkInventory(scenario)).get()
                        : checkInventory(stage);
                if (!passed) throw new AssertionError(version + " inventory stage " + stage);
                render.submit(() -> verifyInventory.invoke(null, scenario)).get();
            }
            for (int stage = 0; stage <= 1; stage++) {
                boolean inWorld = stage == 1;
                render.submit(() -> inventoryStage.invoke(null, inWorld ? 1 : 0)).get();
                if (!checkActions(inWorld)) throw new AssertionError(version + " actions fixture failed");
                render.submit(() -> client.getMethod("verifyActions", boolean.class)
                        .invoke(null, inWorld)).get();
            }
            if (!render.submit(() -> checkTiming(client)).get()) {
                throw new AssertionError(version + " timing hooks failed");
            }
            if (!checkDisconnect()) {
                throw new AssertionError(version + " safe retryable disconnect failed");
            }
        }
        System.out.println(version + " player, world, inventory, actions and disconnect fixture OK");
    }

    private static void check(boolean condition, String version, int stage) {
        if (!condition) throw new AssertionError(version + " local player stage " + stage);
    }

    private static final Map<String, String> SOURCES = Map.ofEntries(
        Map.entry("com/mojang/blaze3d/platform/InputConstants", """
            package com.mojang.blaze3d.platform;
            public class InputConstants {
                public enum Type { KEYSYM, SCANCODE, MOUSE }
                public record Key(Type type, int value) {
                    public Type getType() { return type; }
                    public int getValue() { return value; }
                }
            }
            """),
        Map.entry("com/mojang/blaze3d/platform/Window", """
            package com.mojang.blaze3d.platform;
            public class Window {
                public long __WINDOW__() { return 123; }
            }
            """),
        Map.entry("org/lwjgl/glfw/GLFW", """
            package org.lwjgl.glfw;
            import net.minecraft.client.Minecraft;
            public class GLFW {
                public static int glfwGetMouseButton(long window, int button) {
                    Minecraft.onGameThread();
                    if (window != 123 || button != 0) throw new AssertionError("wrong GLFW arguments");
                    return 1;
                }
            }
            """),
        Map.entry("net/minecraft/client/OptionInstance", """
            package net.minecraft.client;
            public class OptionInstance<T> {
                private T value;
                public OptionInstance(T value) { this.value = value; }
                public T get() { return value; }
            }
            """),
        Map.entry("net/minecraft/client/Camera", """
            package net.minecraft.client;
            import net.minecraft.world.phys.Vec3;
            public class Camera {
                public Vec3 __CAMERA_POS__() { return new Vec3(1, 2, 3); }
                public float __CAMERA_YAW__() { return 10; }
                public float __CAMERA_PITCH__() { return 20; }
                public boolean isDetached() { return true; }
            }
            """),
        Map.entry("net/minecraft/client/renderer/GameRenderer", """
            package net.minecraft.client.renderer;
            import net.minecraft.client.Camera;
            public class GameRenderer {
                private final Camera camera = new Camera();
                public Camera getMainCamera() { return camera; }
                private __FOV__ getFov(Camera camera, float partialTick, boolean worldFov) {
                    if (!worldFov) return 70;
                    return 80 + (partialTick * 10);
                }
                public void render() {
                    getFov(camera, 0.25f, true);
                    getFov(camera, 0.75f, false);
                }
            }
            """),
        Map.entry("net/minecraft/client/DeltaTracker", """
            package net.minecraft.client;
            public interface DeltaTracker {
                class Timer implements DeltaTracker {
                    private final float msPerTick;
                    public Timer(float rate) { msPerTick = 1000.0f / rate; }
                    public float milliseconds() { return msPerTick; }
                }
            }
            """),
        Map.entry("net/minecraft/world/TickRateManager", """
            package net.minecraft.world;
            import net.minecraft.client.Minecraft;
            public class TickRateManager {
                private float rate = 20.0f;
                public void setTickRate(float rate) { Minecraft.onGameThread(); this.rate = rate; }
                public float tickrate() { return rate; }
            }
            """),
        Map.entry("net/minecraft/world/InteractionHand", """
            package net.minecraft.world;
            public enum InteractionHand { MAIN_HAND, OFF_HAND }
            """),
        Map.entry("net/minecraft/world/InteractionResult", """
            package net.minecraft.world;
            public class InteractionResult {}
            """),
        Map.entry("net/minecraft/resources/__RESOURCE__", """
            package net.minecraft.resources;
            public record __RESOURCE__(String value) {
                @Override public String toString() { return value; }
            }
            """),
        Map.entry("net/minecraft/resources/ResourceKey", """
            package net.minecraft.resources;
            public record ResourceKey(__RESOURCE__ __LOCATION__) {}
            """),
        Map.entry("net/minecraft/core/BlockPos", """
            package net.minecraft.core;
            public class BlockPos extends Vec3i {
                public BlockPos(int x, int y, int z) { super(x, y, z); }
            }
            """),
        Map.entry("net/minecraft/core/Vec3i", """
            package net.minecraft.core;
            public class Vec3i {
                private final int x, y, z;
                public Vec3i(int x, int y, int z) { this.x = x; this.y = y; this.z = z; }
                public int getX() { return x; }
                public int getY() { return y; }
                public int getZ() { return z; }
            }
            """),
        Map.entry("net/minecraft/core/Direction", """
            package net.minecraft.core;
            public enum Direction {
                DOWN, UP, NORTH, SOUTH, WEST, EAST;
                public int get3DDataValue() { return ordinal(); }
                public static Direction from3DDataValue(int value) { return values()[value]; }
            }
            """),
        Map.entry("net/minecraft/world/phys/HitResult", """
            package net.minecraft.world.phys;
            public abstract class HitResult {
                public enum Type { MISS, BLOCK, ENTITY }
                protected final Vec3 location;
                protected HitResult(Vec3 location) { this.location = location; }
                public abstract Type getType();
                public Vec3 getLocation() { return location; }
            }
            """),
        Map.entry("net/minecraft/world/phys/BlockHitResult", """
            package net.minecraft.world.phys;
            import net.minecraft.core.*;
            public class BlockHitResult extends HitResult {
                private final Type type;
                private final BlockPos pos;
                private final Direction face;
                private final boolean inside;
                public BlockHitResult(Vec3 location, Type type) {
                    this(location, Direction.UP, new BlockPos(0, -1, 0), false, type);
                }
                public BlockHitResult(Vec3 location, Direction face, BlockPos pos, boolean inside) {
                    this(location, face, pos, inside, Type.BLOCK);
                }
                private BlockHitResult(Vec3 location, Direction face, BlockPos pos, boolean inside, Type type) {
                    super(location);
                    this.type = type;
                    this.pos = pos;
                    this.face = face;
                    this.inside = inside;
                }
                public Type getType() { return type; }
                public BlockPos getBlockPos() { return pos; }
                public Direction getDirection() { return face; }
                public boolean isInside() { return inside; }
            }
            """),
        Map.entry("net/minecraft/world/phys/EntityHitResult", """
            package net.minecraft.world.phys;
            import net.minecraft.world.entity.Entity;
            public class EntityHitResult extends HitResult {
                private final Entity entity;
                public EntityHitResult(Entity entity) { super(new Vec3(4, 5, -50)); this.entity = entity; }
                public Type getType() { return Type.ENTITY; }
                public Entity getEntity() { return entity; }
            }
            """),
        Map.entry("net/minecraft/world/phys/shapes/VoxelShape", """
            package net.minecraft.world.phys.shapes;
            public record VoxelShape(boolean isEmpty) {}
            """),
        Map.entry("net/minecraft/world/level/material/FluidState", """
            package net.minecraft.world.level.material;
            public record FluidState(boolean isEmpty) {}
            """),
        Map.entry("net/minecraft/world/level/block/Block", """
            package net.minecraft.world.level.block;
            import net.minecraft.world.level.block.state.BlockBehaviour;
            public class Block extends BlockBehaviour {
                public Block(String name) { super(name); }
            }
            """),
        Map.entry("net/minecraft/world/level/block/state/BlockBehaviour", """
            package net.minecraft.world.level.block.state;
            import net.minecraft.core.BlockPos;
            import net.minecraft.world.level.BlockGetter;
            import net.minecraft.world.level.block.Block;
            import net.minecraft.world.level.material.FluidState;
            import net.minecraft.world.phys.shapes.VoxelShape;
            public class BlockBehaviour {
                private final String name;
                public BlockBehaviour(String name) { this.name = name; }
                public String getDescriptionId() { return name; }
                public static class BlockStateBase {
                    private final boolean air;
                    protected BlockStateBase(boolean air) { this.air = air; }
                    public boolean isAir() { return air; }
                    public boolean canBeReplaced() { return air; }
                    public VoxelShape getCollisionShape(BlockGetter level, BlockPos pos) { return new VoxelShape(air); }
                    public FluidState getFluidState() { return new FluidState(true); }
                    public Block getBlock() { return new Block(air ? "block.minecraft.air" : "block.minecraft.stone"); }
                }
            }
            """),
        Map.entry("net/minecraft/world/level/block/state/BlockState", """
            package net.minecraft.world.level.block.state;
            public class BlockState extends BlockBehaviour.BlockStateBase {
                public BlockState(boolean air) { super(air); }
            }
            """),
        Map.entry("net/minecraft/world/level/BlockGetter", """
            package net.minecraft.world.level;
            import net.minecraft.world.phys.BlockHitResult;
            public interface BlockGetter {
                BlockHitResult clip(ClipContext context);
            }
            """),
        Map.entry("net/minecraft/world/level/ClipContext", """
            package net.minecraft.world.level;
            import net.minecraft.world.entity.Entity;
            import net.minecraft.world.phys.Vec3;
            public record ClipContext(Vec3 from, Vec3 to, Block block, Fluid fluid, Entity player) {
                public enum Block { COLLIDER, OUTLINE }
                public enum Fluid { NONE, ANY }
            }
            """),
        Map.entry("net/minecraft/world/level/Level", """
            package net.minecraft.world.level;
            import net.minecraft.client.Minecraft;
            import net.minecraft.core.BlockPos;
            import net.minecraft.resources.*;
            import net.minecraft.world.level.block.state.BlockState;
            import net.minecraft.world.phys.*;
            public class Level implements BlockGetter {
                public String dimension = "minecraft:overworld";
                public ResourceKey dimension() {
                    Minecraft.onGameThread();
                    return new ResourceKey(new __RESOURCE__(dimension));
                }
                public BlockState getBlockState(BlockPos pos) {
                    Minecraft.onGameThread();
                    return new BlockState(pos.getY() >= 0);
                }
                public BlockHitResult clip(ClipContext context) {
                    Minecraft.onGameThread();
                    if (context.player() != Minecraft.getInstance().player) throw new AssertionError("wrong raycaster");
                    boolean hit = context.block() == ClipContext.Block.OUTLINE && context.fluid() == ClipContext.Fluid.ANY;
                    return new BlockHitResult(context.to(), hit ? HitResult.Type.BLOCK : HitResult.Type.MISS);
                }
            }
            """),
        Map.entry("net/minecraft/client/multiplayer/ClientPacketListener", """
            package net.minecraft.client.multiplayer;
            import java.util.*;
            import net.minecraft.client.Minecraft;
            import net.minecraft.network.chat.Component;
            import net.minecraft.world.level.GameType;
            public class ClientPacketListener {
                public Collection<PlayerInfo> getOnlinePlayers() {
                    Minecraft.onGameThread();
                    return List.of(new PlayerInfo(GameType.CREATIVE, new Component()), new PlayerInfo(null, null));
                }
            }
            """),
        Map.entry("net/minecraft/client/multiplayer/PlayerInfo", """
            package net.minecraft.client.multiplayer;
            import com.mojang.authlib.GameProfile;
            import net.minecraft.network.chat.Component;
            import net.minecraft.world.level.GameType;
            public record PlayerInfo(GameType getGameMode, Component getTabListDisplayName) {
                public GameProfile getProfile() { return new GameProfile(); }
                public int getLatency() { return 25; }
            }
            """),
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
            import com.mojang.blaze3d.platform.Window;
            import java.util.concurrent.ExecutorService;
            import net.minecraft.client.gui.screens.*;
            import net.minecraft.client.gui.screens.inventory.*;
            import net.minecraft.client.multiplayer.*;
            import net.minecraft.client.player.LocalPlayer;
            import net.minecraft.util.thread.BlockableEventLoop;
            import net.minecraft.world.entity.Entity;
            import net.minecraft.world.inventory.*;
            import net.minecraft.world.item.ItemStack;
            import net.minecraft.world.phys.*;
            public class Minecraft extends BlockableEventLoop {
                private static final Minecraft INSTANCE = new Minecraft();
                public LocalPlayer player;
                public ClientLevel level;
                public HitResult hitResult;
                public Screen screen;
                public ClientPacketListener getConnection() { onGameThread(); return new ClientPacketListener(); }
                public final MultiPlayerGameMode gameMode = new MultiPlayerGameMode();
                public final MouseHandler mouseHandler = new MouseHandler();
                public final Options options = new Options();
                public final DeltaTracker.Timer __TIMER__ = new DeltaTracker.Timer(20.0f);
                public final net.minecraft.client.renderer.GameRenderer gameRenderer =
                        new net.minecraft.client.renderer.GameRenderer();
                private int rightClickDelay, missTime;
                public Window getWindow() { onGameThread(); return new Window(); }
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
                public static void worldStage(int stage) {
                    onGameThread();
                    switch (stage) {
                        case 0, 4 -> {
                            INSTANCE.level = new ClientLevel();
                            INSTANCE.player = new LocalPlayer();
                        }
                        case 1 -> INSTANCE.level.target.removed = true;
                        case 2 -> INSTANCE.level.target = new Entity(58);
                        case 3 -> INSTANCE.level.dimension = "minecraft:the_nether";
                        case 5 -> { INSTANCE.level = null; INSTANCE.player = null; }
                        case 6 -> { INSTANCE.level = new ClientLevel(); INSTANCE.player = new LocalPlayer(); }
                        case 7 -> INSTANCE.level.target = new Entity(58);
                    }
                    if (stage == 0 || stage == 6) {
                        INSTANCE.level.target.setPos(4, 5, -50);
                        INSTANCE.hitResult = new EntityHitResult(INSTANCE.level.target);
                    }
                }
                public static void inventoryStage(int stage) {
                    onGameThread();
                    INSTANCE.gameMode.clicks = 0;
                    switch (stage) {
                        case 0 -> {
                            INSTANCE.level = null;
                            INSTANCE.player = null;
                            INSTANCE.screen = new Screen();
                        }
                        case 1 -> {
                            INSTANCE.level = new ClientLevel();
                            INSTANCE.player = new LocalPlayer();
                            INSTANCE.player.offhand = new ItemStack(3);
                            INSTANCE.screen = null;
                        }
                        case 2 -> INSTANCE.screen = new ChatScreen();
                        case 3 -> INSTANCE.screen = new InventoryScreen();
                        case 4 -> INSTANCE.screen = new CreativeModeInventoryScreen();
                        case 5 -> {
                            INSTANCE.screen = new AbstractContainerScreen();
                            INSTANCE.player.containerMenu = new AbstractContainerMenu(7, 9, 0, 4);
                        }
                        case 6 -> INSTANCE.player.containerMenu = null;
                    }
                }
                public static void verifyInventory(int stage) {
                    if (stage == 1 && (INSTANCE.player.inventory.selected != 5
                            || INSTANCE.player.dropCalls != 2)) {
                        throw new AssertionError("inventory mutation mismatch");
                    }
                    if (stage == 5 && INSTANCE.gameMode.clicks != 3) {
                        throw new AssertionError("expected 3 synchronized menu clicks, got " + INSTANCE.gameMode.clicks);
                    }
                }
                public static void verifyActions(boolean inWorld) {
                    onGameThread();
                    if (INSTANCE.rightClickDelay != 4 || INSTANCE.missTime != 7
                            || INSTANCE.options.keyAttack.clickCount != (inWorld ? 2 : 1)
                            || INSTANCE.options.gamma().get() != 3.0
                            || INSTANCE.__TIMER__.milliseconds() != 25.0f) {
                        throw new AssertionError("client action state");
                    }
                    if (inWorld) {
                        float interval = Math.max(INSTANCE.__TIMER__.milliseconds(),
                                1000.0f / INSTANCE.level.tickRateManager().tickrate());
                        if (1000.0f / interval != 40.0f || INSTANCE.gameMode.attacked != INSTANCE.level.target
                                || INSTANCE.player.swings != 3 || !INSTANCE.gameMode.usedOnBlock) {
                            throw new AssertionError("attack or effective tick interval");
                        }
                    }
                }
                public void tick() {
                    onGameThread();
                }
                public static float timingStage(int stage) {
                    onGameThread();
                    if (stage == 0) {
                        INSTANCE.level = new ClientLevel();
                        if (INSTANCE.player == null) INSTANCE.player = new LocalPlayer();
                    } else if (stage == 2) {
                        INSTANCE.level = null;
                        INSTANCE.player = null;
                        INSTANCE.tick();
                        return 0.0f;
                    } else {
                        INSTANCE.level.tickRateManager().setTickRate(10.0f);
                    }
                    INSTANCE.tick();
                    INSTANCE.gameRenderer.render();
                    return INSTANCE.level.tickRateManager().tickrate();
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
                public final KeyMapping keyAttack = new KeyMapping();
                public final KeyMapping keyUse = new KeyMapping(), keyUp = new KeyMapping(),
                        keyDown = new KeyMapping(), keyLeft = new KeyMapping(), keyRight = new KeyMapping(),
                        keyJump = new KeyMapping(), keySprint = new KeyMapping(), keyDrop = new KeyMapping(),
                        keySwapOffhand = new KeyMapping();
                public final KeyMapping[] keyHotbarSlots = java.util.stream.Stream.generate(KeyMapping::new)
                        .limit(9).toArray(KeyMapping[]::new);
                private final OptionInstance<Double> gamma = new OptionInstance<>(0.5);
                public OptionInstance<Double> gamma() { return gamma; }
                public OptionInstance<Double> sensitivity() { return new OptionInstance<>(0.75); }
                public OptionInstance<Integer> fov() { return new OptionInstance<>(80); }
                public final KeyMapping keyShift = new KeyMapping() {
                    @Override public void setDown(boolean pressed) {
                        if (pressed) super.setDown(!down);
                    }
                };
            }
            """),
        Map.entry("net/minecraft/client/KeyMapping", """
            package net.minecraft.client;
            import com.mojang.blaze3d.platform.InputConstants;
            public class KeyMapping {
                public boolean down;
                public int clickCount;
                private final InputConstants.Key key = new InputConstants.Key(InputConstants.Type.MOUSE, 0);
                public boolean isDown() { Minecraft.onGameThread(); return down; }
                public void setDown(boolean pressed) { Minecraft.onGameThread(); down = pressed; }
            }
            """),
        Map.entry("net/minecraft/client/player/LocalPlayer", """
            package net.minecraft.client.player;
            import net.minecraft.client.Minecraft;
            import net.minecraft.world.entity.player.Player;
            import net.minecraft.world.item.ItemStack;
            public class LocalPlayer extends Player {
                public boolean respawned;
                public int dropCalls;
                @Override public void setSprinting(boolean value) { Minecraft.onGameThread(); sprinting = value; }
                public void respawn() { Minecraft.onGameThread(); respawned = true; }
                public boolean drop(boolean entireStack) {
                    Minecraft.onGameThread();
                    dropCalls++;
                    ItemStack cur = inventory.items[inventory.selected];
                    if (cur.isEmpty()) return false;
                    inventory.items[inventory.selected] = entireStack ? new ItemStack(0) : new ItemStack(cur.getCount() - 1);
                    return true;
                }
            }
            """),
        Map.entry("net/minecraft/client/multiplayer/ClientLevel", """
            package net.minecraft.client.multiplayer;
            import java.util.List;
            import net.minecraft.client.Minecraft;
            import net.minecraft.world.entity.Entity;
            import net.minecraft.world.TickRateManager;
            import net.minecraft.world.level.Level;
            public class ClientLevel extends Level {
                public Entity target = new Entity(58);
                private final TickRateManager rateManager = new TickRateManager();
                public TickRateManager tickRateManager() { Minecraft.onGameThread(); return rateManager; }
                public Iterable<Entity> entitiesForRendering() {
                    Minecraft.onGameThread();
                    return List.of(Minecraft.getInstance().player, target);
                }
                public Entity getEntity(int id) {
                    Minecraft.onGameThread();
                    return id == 57 ? Minecraft.getInstance().player : id == 58 ? target : null;
                }
            }
            """),
        Map.entry("net/minecraft/client/multiplayer/MultiPlayerGameMode", """
            package net.minecraft.client.multiplayer;
            import net.minecraft.client.Minecraft;
            import net.minecraft.client.player.LocalPlayer;
            import net.minecraft.core.BlockPos;
            import net.minecraft.core.Direction;
            import net.minecraft.world.InteractionHand;
            import net.minecraft.world.InteractionResult;
            import net.minecraft.world.entity.Entity;
            import net.minecraft.world.entity.player.Player;
            import net.minecraft.world.inventory.ClickType;
            import net.minecraft.world.item.ItemStack;
            import net.minecraft.world.level.GameType;
            import net.minecraft.world.phys.BlockHitResult;
            public class MultiPlayerGameMode {
                public int clicks;
                public Entity attacked;
                public boolean usedOnBlock;
                private boolean destroying;
                private float destroyProgress;
                public void attack(Player player, Entity target) {
                    Minecraft.onGameThread();
                    if (player.swings != 0) throw new AssertionError("swing preceded attack");
                    attacked = target;
                }
                public InteractionResult useItemOn(LocalPlayer player, InteractionHand hand, BlockHitResult hit) {
                    Minecraft.onGameThread();
                    if (hand != InteractionHand.OFF_HAND || hit.getDirection() != Direction.NORTH
                            || hit.getBlockPos().getY() != 65 || hit.getLocation().z != 2.25 || !hit.isInside()) {
                        throw new AssertionError("block hit arguments");
                    }
                    usedOnBlock = true;
                    return new InteractionResult();
                }
                public boolean startDestroyBlock(BlockPos pos, Direction face) {
                    Minecraft.onGameThread();
                    destroying = pos.getY() == 65 && face == Direction.NORTH;
                    destroyProgress = 0.25f;
                    return destroying;
                }
                public boolean continueDestroyBlock(BlockPos pos, Direction face) {
                    Minecraft.onGameThread();
                    if (!destroying || pos.getY() != 65 || face != Direction.NORTH) return false;
                    destroyProgress += 0.25f;
                    return true;
                }
                public void stopDestroyBlock() { Minecraft.onGameThread(); destroying = false; }
                public boolean isDestroying() { Minecraft.onGameThread(); return destroying; }
                public GameType getPlayerMode() { return GameType.CREATIVE; }
                public void handleInventoryMouseClick(int containerId, int slotId, int button, ClickType clickType, Player player) {
                    Minecraft.onGameThread();
                    if (player.containerMenu == null || player.containerMenu.containerId != containerId) {
                        throw new AssertionError("containerId mismatch");
                    }
                    clicks++;
                    if (clickType == ClickType.PICKUP) {
                        var slot = player.containerMenu.slots.get(slotId);
                        ItemStack prev = slot.stack;
                        slot.stack = player.containerMenu.carried;
                        player.containerMenu.carried = prev;
                    } else if (clickType == ClickType.SWAP && button == 40) {
                        var slot = player.containerMenu.slots.get(slotId);
                        ItemStack prev = slot.stack;
                        slot.stack = player.offhand;
                        player.offhand = prev;
                    }
                }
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
                private final int id;
                public boolean removed;
                public Entity() { this(57); }
                public Entity(int id) { this.id = id; }
                public double xo = 1, yo = 2, zo = 3;
                public float yRot, xRot, yRotO, xRotO;
                public __FALL__;
                public int tickCount = 42;
                protected boolean sprinting;
                private boolean grounded;
                private Vec3 position = new Vec3(4, 5, 6), velocity = new Vec3(0, 0, 0);
                public int getId() { Minecraft.onGameThread(); return id; }
                public boolean isRemoved() { Minecraft.onGameThread(); return removed; }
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
            import net.minecraft.client.Minecraft;
            import net.minecraft.world.InteractionHand;
            import net.minecraft.world.item.ItemStack;
            public class LivingEntity extends Entity {
                public int swings;
                public void swing(InteractionHand hand) {
                    Minecraft.onGameThread();
                    if (hand != InteractionHand.MAIN_HAND) throw new AssertionError("wrong attack hand");
                    swings++;
                }
                public float health = 17.0f;
                public int hurtTime = 4;
                public ItemStack offhand = new ItemStack(0);
                @Override public boolean isAlive() { return health > 0; }
                public float getHealth() { return health; }
                public float getMaxHealth() { return 20.0f; }
                public float getAbsorptionAmount() { return 2.0f; }
                public boolean isFallFlying() { return false; }
                public boolean isUsingItem() { return true; }
                public int getUseItemRemainingTicks() { return 7; }
                public ItemStack getItemBySlot(EquipmentSlot slot) {
                    if (slot == EquipmentSlot.OFFHAND) return offhand;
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
            import net.minecraft.world.inventory.AbstractContainerMenu;
            public class Player extends net.minecraft.world.entity.LivingEntity {
                public final Inventory inventory = new Inventory();
                public AbstractContainerMenu containerMenu = new AbstractContainerMenu(0, 1, 0);
                public Inventory getInventory() { return inventory; }
                public GameProfile getGameProfile() { return new GameProfile(); }
                public FoodData getFoodData() { return new FoodData(); }
                public Abilities getAbilities() { return new Abilities(); }
                public float getAttackStrengthScale(float partialTick) { return 0.625f + partialTick; }
            }
            """),
        Map.entry("net/minecraft/world/entity/player/Inventory", """
            package net.minecraft.world.entity.player;
            import net.minecraft.client.Minecraft;
            import net.minecraft.world.item.ItemStack;
            public class Inventory {
                public int selected = 2;
                public final ItemStack[] items = new ItemStack[36];
                public Inventory() {
                    for (int i = 0; i < items.length; i++) items[i] = new ItemStack(0);
                    items[0] = new ItemStack(1);
                    items[2] = new ItemStack(5);
                    items[35] = new ItemStack(12);
                }
                public ItemStack getItem(int index) { Minecraft.onGameThread(); return items[index]; }
                public int getContainerSize() { return 41; }
            }
            """),
        Map.entry("net/minecraft/core/NonNullList", """
            package net.minecraft.core;
            import java.util.ArrayList;
            public class NonNullList<E> extends ArrayList<E> {}
            """),
        Map.entry("net/minecraft/world/inventory/Slot", """
            package net.minecraft.world.inventory;
            import net.minecraft.world.item.ItemStack;
            public class Slot {
                public ItemStack stack;
                public Slot(ItemStack stack) { this.stack = stack; }
                public ItemStack getItem() { return stack; }
            }
            """),
        Map.entry("net/minecraft/world/inventory/AbstractContainerMenu", """
            package net.minecraft.world.inventory;
            import net.minecraft.core.NonNullList;
            import net.minecraft.world.item.ItemStack;
            public class AbstractContainerMenu {
                public final int containerId;
                public final NonNullList<Slot> slots = new NonNullList<>();
                public ItemStack carried = new ItemStack(0);
                public AbstractContainerMenu(int containerId, int... counts) {
                    this.containerId = containerId;
                    for (int count : counts) slots.add(new Slot(new ItemStack(count)));
                }
                public ItemStack getCarried() { return carried; }
            }
            """),
        Map.entry("net/minecraft/world/inventory/ClickType", """
            package net.minecraft.world.inventory;
            public enum ClickType { PICKUP, QUICK_MOVE, SWAP, THROW }
            """),
        Map.entry("net/minecraft/client/gui/screens/Screen", """
            package net.minecraft.client.gui.screens;
            public class Screen {}
            """),
        Map.entry("net/minecraft/client/gui/screens/ChatScreen", """
            package net.minecraft.client.gui.screens;
            public class ChatScreen extends Screen {}
            """),
        Map.entry("net/minecraft/client/gui/screens/inventory/AbstractContainerScreen", """
            package net.minecraft.client.gui.screens.inventory;
            import net.minecraft.client.gui.screens.Screen;
            public class AbstractContainerScreen extends Screen {}
            """),
        Map.entry("net/minecraft/client/gui/screens/inventory/InventoryScreen", """
            package net.minecraft.client.gui.screens.inventory;
            public class InventoryScreen extends AbstractContainerScreen {}
            """),
        Map.entry("net/minecraft/client/gui/screens/inventory/CreativeModeInventoryScreen", """
            package net.minecraft.client.gui.screens.inventory;
            public class CreativeModeInventoryScreen extends AbstractContainerScreen {}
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
            public class GameProfile {
                public String __NAME__() { return "FixturePlayer"; }
                public java.util.UUID __ID__() { return new java.util.UUID(0xabcdefL, -1); }
            }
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
