import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import javax.tools.ToolProvider;

/** Lunar 1.8.9 client with MCP names: no version.json, fields instead of Mojang accessors. */
final class LegacyFixture {
    private static native boolean check(int stage);

    static void run(Path output) throws Exception {
        Path root = output.resolve("1.8.9-lunar");
        Path classes = Files.createDirectories(root.resolve("classes"));
        var args = new ArrayList<>(java.util.List.of("-d", classes.toString()));
        for (var source : SOURCES.entrySet()) {
            Path file = root.resolve(source.getKey() + ".java");
            Files.createDirectories(file.getParent());
            Files.writeString(file, source.getValue());
            args.add(file.toString());
        }
        if (ToolProvider.getSystemJavaCompiler().run(null, null, null, args.toArray(String[]::new)) != 0) {
            throw new AssertionError("Cannot compile legacy fixture");
        }
        try (var loader = new URLClassLoader(new URL[]{classes.toUri().toURL()}, LegacyFixture.class.getClassLoader());
             ExecutorService client = Executors.newSingleThreadExecutor(job -> {
                 var thread = new Thread(job, "Client thread");
                 thread.setContextClassLoader(loader);
                 return thread;
             })) {
            Class.forName("com.moonsworth.lunar.genesis.Genesis", true, loader);
            var minecraft = Class.forName("net.minecraft.client.Minecraft", true, loader);
            client.submit(() -> minecraft.getMethod("setup", ExecutorService.class).invoke(null, client)).get();
            if (!client.submit(() -> check(0)).get()) throw new AssertionError("legacy client-thread checks");
            // Off the client thread, operations go through addScheduledTask and its ListenableFuture.
            if (!check(1)) throw new AssertionError("legacy scheduled-task checks");
            if (!(boolean) client.submit(() -> minecraft.getMethod("verify").invoke(null)).get()) {
                throw new AssertionError("legacy fixture state after writes");
            }
        }
        System.out.println("1.8.9 lunar legacy world, player, inventory and client state fixture OK");
    }

    private static final Map<String, String> SOURCES = Map.ofEntries(
        Map.entry("com/moonsworth/lunar/genesis/Genesis", """
            package com.moonsworth.lunar.genesis;
            public class Genesis {}
            """),
        Map.entry("com/google/common/util/concurrent/ListenableFuture", """
            package com.google.common.util.concurrent;
            public interface ListenableFuture<V> extends java.util.concurrent.Future<V> {}
            """),
        Map.entry("com/mojang/authlib/GameProfile", """
            package com.mojang.authlib;
            public class GameProfile {
                private final String name;
                public GameProfile(String name) { this.name = name; }
                public String getName() { return name; }
            }
            """),
        Map.entry("net/minecraft/util/IThreadListener", """
            package net.minecraft.util;
            import com.google.common.util.concurrent.ListenableFuture;
            public interface IThreadListener {
                ListenableFuture<Object> addScheduledTask(Runnable task);
                boolean isCallingFromMinecraftThread();
            }
            """),
        Map.entry("net/minecraft/client/Minecraft", """
            package net.minecraft.client;
            import com.google.common.util.concurrent.ListenableFuture;
            import java.util.concurrent.ExecutorService;
            import java.util.concurrent.FutureTask;
            import net.minecraft.client.entity.EntityPlayerSP;
            import net.minecraft.client.multiplayer.*;
            import net.minecraft.client.settings.GameSettings;
            import net.minecraft.entity.Entity;
            import net.minecraft.item.*;
            import net.minecraft.util.*;
            public class Minecraft implements IThreadListener {
                static Minecraft instance;
                static ExecutorService executor;
                static Thread clientThread;
                public EntityPlayerSP thePlayer;
                public WorldClient theWorld;
                public PlayerControllerMP playerController = new PlayerControllerMP();
                public MovingObjectPosition objectMouseOver;
                public GameSettings gameSettings = new GameSettings();
                public Timer timer = new Timer();
                private final Session session = new Session();
                public static Minecraft getMinecraft() { return instance; }
                public Session getSession() { return session; }
                public boolean isCallingFromMinecraftThread() { return Thread.currentThread() == clientThread; }
                static final class Task extends FutureTask<Object> implements ListenableFuture<Object> {
                    Task(Runnable task) { super(task, null); }
                }
                public ListenableFuture<Object> addScheduledTask(Runnable task) {
                    var future = new Task(task);
                    executor.execute(future);
                    return future;
                }
                public static void setup(ExecutorService client) {
                    executor = client;
                    clientThread = Thread.currentThread();
                    var mc = new Minecraft();
                    var world = new WorldClient();
                    var player = new EntityPlayerSP(10);
                    var zombie = new net.minecraft.entity.EntityLivingBase(11);
                    zombie.posX = 5; zombie.posY = 64; zombie.posZ = 5;
                    player.posX = 1.5; player.posY = 64; player.posZ = -2.5;
                    player.prevPosX = 1; player.prevPosY = 64; player.prevPosZ = -2;
                    player.motionX = 0.25; player.motionY = -0.5; player.motionZ = 0;
                    player.rotationYaw = 90; player.rotationPitch = 15;
                    player.onGround = true;
                    player.ticksExisted = 40;
                    player.ridingEntity = zombie;
                    var sword = new ItemStack(new Item("item.swordDiamond"), 1, 3, 1561);
                    sword.enchantments.put(16, 5);
                    sword.enchantments.put(200, 1);
                    player.equipment[0] = sword;
                    player.equipment[1] = new ItemStack(new Item("item.bootsIron"), 1, 0, 195);
                    player.inventory.mainInventory[0] = sword;
                    player.inventory.mainInventory[1] = new ItemStack(new Item("item.arrow"), 0, 0, 0);
                    world.loadedEntityList.add(player);
                    world.loadedEntityList.add(zombie);
                    mc.thePlayer = player;
                    mc.theWorld = world;
                    mc.objectMouseOver = new MovingObjectPosition(
                            new Vec3(1.5, 63, 2.5), EnumFacing.UP, new BlockPos(1, 62, 2));
                    instance = mc;
                }
                public static boolean verify() {
                    var player = instance.thePlayer;
                    return !player.onGround && player.swings == 1 && "hello".equals(player.lastChat)
                            && instance.gameSettings.gammaSetting == 4.0f
                            && instance.timer.timerSpeed == 2.0f
                            && instance.gameSettings.keyBindJump.pressed;
                }
            }
            """),
        Map.entry("net/minecraft/util/Session", """
            package net.minecraft.util;
            public class Session {
                public String getUsername() { return "Legacy"; }
                public String getPlayerID() { return "069a79f444e94726a5befca90e38aaf5"; }
            }
            """),
        Map.entry("net/minecraft/util/Timer", """
            package net.minecraft.util;
            public class Timer { public float timerSpeed = 1.5f; }
            """),
        Map.entry("net/minecraft/client/settings/KeyBinding", """
            package net.minecraft.client.settings;
            public class KeyBinding { public boolean pressed; public int keyCode; }
            """),
        Map.entry("net/minecraft/client/settings/GameSettings", """
            package net.minecraft.client.settings;
            public class GameSettings {
                public float mouseSensitivity = 0.5f, fovSetting = 90.4f, gammaSetting = 1.0f;
                public KeyBinding keyBindJump = new KeyBinding();
            }
            """),
        Map.entry("net/minecraft/world/WorldProvider", """
            package net.minecraft.world;
            public class WorldProvider { public int dimensionId = -1; }
            """),
        Map.entry("net/minecraft/world/WorldSettings", """
            package net.minecraft.world;
            public class WorldSettings {
                public enum GameType { NOT_SET, SURVIVAL, CREATIVE, ADVENTURE, SPECTATOR }
            }
            """),
        Map.entry("net/minecraft/world/World", """
            package net.minecraft.world;
            import java.util.*;
            import net.minecraft.block.Block;
            import net.minecraft.block.state.IBlockState;
            import net.minecraft.entity.Entity;
            import net.minecraft.util.*;
            public class World {
                public WorldProvider provider = new WorldProvider();
                public final List<Entity> loadedEntityList = new ArrayList<>();
                public List<Entity> getLoadedEntityList() { return loadedEntityList; }
                public IBlockState getBlockState(BlockPos pos) {
                    return pos.getY() < 64 ? Block.STONE_STATE : Block.AIR_STATE;
                }
                public MovingObjectPosition rayTraceBlocks(Vec3 from, Vec3 to, boolean liquids,
                        boolean ignoreWithoutBox, boolean lastUncollidable) {
                    if (!liquids || ignoreWithoutBox || lastUncollidable) return null;
                    return new MovingObjectPosition(new Vec3(to.xCoord, 63, to.zCoord), EnumFacing.NORTH,
                            new BlockPos(4, 62, 6));
                }
            }
            """),
        Map.entry("net/minecraft/client/multiplayer/WorldClient", """
            package net.minecraft.client.multiplayer;
            import net.minecraft.entity.Entity;
            public class WorldClient extends net.minecraft.world.World {
                public Entity getEntityByID(int id) {
                    for (Entity entity : loadedEntityList) if (entity.getEntityId() == id) return entity;
                    return null;
                }
            }
            """),
        Map.entry("net/minecraft/client/multiplayer/PlayerControllerMP", """
            package net.minecraft.client.multiplayer;
            import net.minecraft.world.WorldSettings;
            public class PlayerControllerMP {
                public float curBlockDamageMP = 0.375f;
                public WorldSettings.GameType currentGameType = WorldSettings.GameType.CREATIVE;
                public boolean isHittingBlock = true;
            }
            """),
        Map.entry("net/minecraft/entity/Entity", """
            package net.minecraft.entity;
            import java.util.UUID;
            import net.minecraft.util.AxisAlignedBB;
            public class Entity {
                public double prevPosX, prevPosY, prevPosZ, posX, posY, posZ, motionX, motionY, motionZ;
                public int ticksExisted;
                public float rotationYaw, rotationPitch, prevRotationYaw, prevRotationPitch, fallDistance = 2.5f;
                public boolean onGround, isDead;
                public Entity ridingEntity;
                private final int id;
                public Entity(int id) { this.id = id; }
                public int getEntityId() { return id; }
                public UUID getUniqueID() { return new UUID(0, id); }
                public void setVelocity(double x, double y, double z) { motionX = x; motionY = y; motionZ = z; }
                public boolean isEntityAlive() { return !isDead; }
                public AxisAlignedBB getEntityBoundingBox() {
                    return new AxisAlignedBB(posX - 0.5, posY, posZ - 0.5, posX + 0.5, posY + 2, posZ + 0.5);
                }
                public float getEyeHeight() { return 1.62f; }
                public boolean isSneaking() { return false; }
                public boolean isSprinting() { return true; }
                public boolean isInvisible() { return false; }
                public String getCustomNameTag() { return id == 11 ? "Bob" : ""; }
                public void setPosition(double x, double y, double z) { posX = x; posY = y; posZ = z; }
            }
            """),
        Map.entry("net/minecraft/entity/EntityList", """
            package net.minecraft.entity;
            public class EntityList {
                public static String getEntityString(Entity entity) {
                    return entity instanceof net.minecraft.entity.player.EntityPlayer ? null : "Zombie";
                }
            }
            """),
        Map.entry("net/minecraft/entity/EntityLivingBase", """
            package net.minecraft.entity;
            import java.util.*;
            import net.minecraft.item.ItemStack;
            import net.minecraft.potion.PotionEffect;
            public class EntityLivingBase extends Entity {
                public int hurtTime = 2;
                public int swings;
                public final ItemStack[] equipment = new ItemStack[5];
                public EntityLivingBase(int id) { super(id); }
                public float getHealth() { return 15; }
                public float getMaxHealth() { return 20; }
                public ItemStack getEquipmentInSlot(int slot) { return equipment[slot]; }
                public float getAbsorptionAmount() { return 0; }
                public ItemStack getHeldItem() { return equipment[0]; }
                public Collection<PotionEffect> getActivePotionEffects() {
                    return List.of(new PotionEffect(1, 200, 1), new PotionEffect(31, 5, 0));
                }
                public void swingItem() { swings++; }
            }
            """),
        Map.entry("net/minecraft/entity/player/EntityPlayer", """
            package net.minecraft.entity.player;
            import com.mojang.authlib.GameProfile;
            import net.minecraft.util.FoodStats;
            public class EntityPlayer extends net.minecraft.entity.EntityLivingBase {
                public InventoryPlayer inventory = new InventoryPlayer();
                public PlayerCapabilities capabilities = new PlayerCapabilities();
                public EntityPlayer(int id) { super(id); }
                public GameProfile getGameProfile() { return new GameProfile("Legacy"); }
                public FoodStats getFoodStats() { return new FoodStats(); }
                public boolean isUsingItem() { return true; }
                public int getItemInUseCount() { return 7; }
            }
            """),
        Map.entry("net/minecraft/entity/player/PlayerCapabilities", """
            package net.minecraft.entity.player;
            public class PlayerCapabilities { public boolean isFlying = true, allowFlying = true, isCreativeMode; }
            """),
        Map.entry("net/minecraft/entity/player/InventoryPlayer", """
            package net.minecraft.entity.player;
            import net.minecraft.item.ItemStack;
            public class InventoryPlayer {
                public int currentItem = 3;
                public final ItemStack[] mainInventory = new ItemStack[36];
                public ItemStack getStackInSlot(int slot) { return slot < 36 ? mainInventory[slot] : null; }
            }
            """),
        Map.entry("net/minecraft/client/entity/EntityPlayerSP", """
            package net.minecraft.client.entity;
            public class EntityPlayerSP extends net.minecraft.entity.player.EntityPlayer {
                public String lastChat;
                public EntityPlayerSP(int id) { super(id); }
                public void sendChatMessage(String message) { lastChat = message; }
            }
            """),
        Map.entry("net/minecraft/util/FoodStats", """
            package net.minecraft.util;
            public class FoodStats {
                public int getFoodLevel() { return 18; }
                public float getSaturationLevel() { return 2.5f; }
            }
            """),
        Map.entry("net/minecraft/item/Item", """
            package net.minecraft.item;
            public class Item {
                private final String name;
                public Item(String name) { this.name = name; }
                public String getUnlocalizedName() { return name; }
            }
            """),
        Map.entry("net/minecraft/item/ItemStack", """
            package net.minecraft.item;
            import java.util.*;
            public class ItemStack {
                public int stackSize;
                private final Item item;
                private final int damage, maxDamage;
                public final Map<Integer, Integer> enchantments = new LinkedHashMap<>();
                public ItemStack(Item item, int size, int damage, int maxDamage) {
                    this.item = item; stackSize = size; this.damage = damage; this.maxDamage = maxDamage;
                }
                public Item getItem() { return item; }
                public int getItemDamage() { return damage; }
                public int getMaxDamage() { return maxDamage; }
            }
            """),
        Map.entry("net/minecraft/enchantment/EnchantmentHelper", """
            package net.minecraft.enchantment;
            import java.util.Map;
            public class EnchantmentHelper {
                public static Map<Integer, Integer> getEnchantments(net.minecraft.item.ItemStack stack) {
                    return stack.enchantments;
                }
            }
            """),
        Map.entry("net/minecraft/enchantment/Enchantment", """
            package net.minecraft.enchantment;
            public class Enchantment {
                private static final Enchantment[] enchantmentsList = new Enchantment[256];
                static { enchantmentsList[16] = new Enchantment("enchantment.damage.all"); }
                private final String name;
                Enchantment(String name) { this.name = name; }
                public String getName() { return name; }
            }
            """),
        Map.entry("net/minecraft/potion/Potion", """
            package net.minecraft.potion;
            public class Potion {
                public static final Potion[] potionTypes = new Potion[32];
                static { potionTypes[1] = new Potion("potion.moveSpeed"); }
                private final String name;
                Potion(String name) { this.name = name; }
                public String getName() { return name; }
            }
            """),
        Map.entry("net/minecraft/potion/PotionEffect", """
            package net.minecraft.potion;
            public class PotionEffect {
                private final int id, duration, amplifier;
                public PotionEffect(int id, int duration, int amplifier) {
                    this.id = id; this.duration = duration; this.amplifier = amplifier;
                }
                public int getPotionID() { return id; }
                public int getAmplifier() { return amplifier; }
                public int getDuration() { return duration; }
            }
            """),
        Map.entry("net/minecraft/util/MovingObjectPosition", """
            package net.minecraft.util;
            public class MovingObjectPosition {
                public enum MovingObjectType { MISS, BLOCK, ENTITY }
                public MovingObjectType typeOfHit;
                public Vec3 hitVec;
                public net.minecraft.entity.Entity entityHit;
                public EnumFacing sideHit;
                private final BlockPos blockPos;
                public MovingObjectPosition(Vec3 hit, EnumFacing side, BlockPos pos) {
                    typeOfHit = MovingObjectType.BLOCK; hitVec = hit; sideHit = side; blockPos = pos;
                }
                public BlockPos getBlockPos() { return blockPos; }
            }
            """),
        Map.entry("net/minecraft/util/Vec3", """
            package net.minecraft.util;
            public class Vec3 {
                public final double xCoord, yCoord, zCoord;
                public Vec3(double x, double y, double z) { xCoord = x; yCoord = y; zCoord = z; }
            }
            """),
        Map.entry("net/minecraft/util/Vec3i", """
            package net.minecraft.util;
            public class Vec3i {
                private final int x, y, z;
                public Vec3i(int x, int y, int z) { this.x = x; this.y = y; this.z = z; }
                public int getX() { return x; }
                public int getY() { return y; }
                public int getZ() { return z; }
            }
            """),
        Map.entry("net/minecraft/util/BlockPos", """
            package net.minecraft.util;
            public class BlockPos extends Vec3i {
                public BlockPos(int x, int y, int z) { super(x, y, z); }
            }
            """),
        Map.entry("net/minecraft/util/EnumFacing", """
            package net.minecraft.util;
            public enum EnumFacing {
                DOWN, UP, NORTH, SOUTH, WEST, EAST;
                public int getIndex() { return ordinal(); }
                public static EnumFacing getFront(int index) { return values()[index]; }
            }
            """),
        Map.entry("net/minecraft/util/AxisAlignedBB", """
            package net.minecraft.util;
            public class AxisAlignedBB {
                public final double minX, minY, minZ, maxX, maxY, maxZ;
                public AxisAlignedBB(double x1, double y1, double z1, double x2, double y2, double z2) {
                    minX = x1; minY = y1; minZ = z1; maxX = x2; maxY = y2; maxZ = z2;
                }
            }
            """),
        Map.entry("net/minecraft/block/state/IBlockState", """
            package net.minecraft.block.state;
            public interface IBlockState { net.minecraft.block.Block getBlock(); }
            """),
        Map.entry("net/minecraft/block/material/Material", """
            package net.minecraft.block.material;
            public class Material {
                public static final Material air = new Material(true), rock = new Material(false);
                private final boolean replaceable;
                Material(boolean replaceable) { this.replaceable = replaceable; }
                public boolean isLiquid() { return false; }
                public boolean isReplaceable() { return replaceable; }
            }
            """),
        Map.entry("net/minecraft/block/Block", """
            package net.minecraft.block;
            import net.minecraft.block.material.Material;
            import net.minecraft.block.state.IBlockState;
            import net.minecraft.util.*;
            import net.minecraft.world.World;
            public class Block {
                public static final Block STONE = new Block("tile.stone", Material.rock),
                        AIR = new Block("tile.air", Material.air);
                public static final IBlockState STONE_STATE = () -> STONE, AIR_STATE = () -> AIR;
                private final String name;
                private final Material material;
                Block(String name, Material material) { this.name = name; this.material = material; }
                public String getUnlocalizedName() { return name; }
                public Material getMaterial() { return material; }
                public boolean isReplaceable(World world, BlockPos pos) { return material.isReplaceable(); }
                public AxisAlignedBB getCollisionBoundingBox(World world, BlockPos pos, IBlockState state) {
                    return this == AIR ? null : new AxisAlignedBB(0, 0, 0, 1, 1, 1);
                }
            }
            """)
    );
}
