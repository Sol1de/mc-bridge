# `mc-mappings` Symbol Appendix

Complete catalog of every semantic `mc-mappings` identifier used by `mc-bridge`, provided by
`mc-mappings` `0.2.1` (`data_version` 5, `schema_version` 2) across all ten supported 1.21 and
1.21.11 configurations. The 1.7.10, 1.8 and 1.8.9 configurations resolve only the subset with an
MCP equivalent plus the legacy-only symbols below (see `mc-mappings` `spec/catalog.md`); every
other symbol is `AbsentInVersion` there.

> **Automated audit:** This file is compiled into the Rust unit test suite
> (`src/runtime/jni/members/cache.rs`, test
> `audit_all_spec_symbols_resolve_across_all_matrix_configurations`), which verifies that every
> class and member listed below resolves with a valid JNI descriptor across all ten profiles and
> matches `mc-mappings`'s catalog counts exactly.

---

## Symbol count

| Group | Classes | Fields | Methods |
| --- | :---: | :---: | :---: |
| Base (`data_version` 1) | 19 | 13 | 36 |
| Common across all 10 configurations | 58 | 76 | 127 |
| Common with version-specific JNI type | 0 | 1 | 4 |
| Scoped to Minecraft `1.21` only | 0 | 0 | 8 |
| Scoped to Minecraft `1.21.11` only | 2 | 0 | 10 |
| **Total per `1.21` profile** | **77** | **90** | **175** |
| **Total per `1.21.11` profile** | **79** | **90** | **177** |

---

## Version-dependent symbols

### 1. Same symbol, version-specific type

Each profile carries the JNI descriptor for its Minecraft version; `MemberCache` inspects the
resolved descriptor and converts the value automatically:

| Symbol | Minecraft `1.21` | Minecraft `1.21.11` |
| --- | --- | --- |
| `entity.fall_distance` | `float` field | `double` field |
| `game_renderer.get_fov` | returns `double` | returns `float` |
| `item_cooldowns.get_cooldown_percent` | `(Item, float)` | `(ItemStack, float)` |
| `move_entity_packet.get_y_rot` / `get_x_rot` | `getyRot()` / `getxRot()` returning `byte` | `getYRot()` / `getXRot()` returning `float` |

### 2. Version-scoped symbols (`catalog.scoped`)

These symbols exist in only one Minecraft version (`ResolveError::AbsentInVersion` in the other is
expected and checked via `MemberCache::is_symbol_in_version`):

- **Minecraft `1.21` only (8 methods):**
  - `set_entity_motion_packet.get_xa`, `get_ya`, `get_za`
  - `teleport_entity_packet.get_x`, `get_y`, `get_z`, `get_y_rot`, `get_x_rot`
- **Minecraft `1.21.11` only (2 classes, 10 methods):**
  - `set_entity_motion_packet.get_movement`
  - `teleport_entity_packet.change`, `teleport_entity_packet.relatives`
  - `position_move_rotation` (class): `.position`, `.y_rot`, `.x_rot`
  - `entity_position_sync_packet` (class): `.id`, `.values`, `.on_ground`
  - `client_packet_listener.handle_entity_position_sync`
- **Minecraft `1.7.10` to `1.8.9` only (8 classes, 31 fields, 20 methods):** MCP
  fields that later versions expose through accessors, and the MCP helpers that replace missing
  concepts. `Mapped::legacy` selects these paths.
  - classes: `world_provider`, `entity_list`, `item_entity`, `enchantment_helper`, `enchantment`, `potion`, `material`, `attribute`
  - `level.provider`, `level.get_block` (1.7.10 only), `level.ray_trace_blocks`
  - `world_provider.dimension_id`
  - `entity.pos_x`, `entity.pos_y`, `entity.pos_z`, `entity.motion_x`, `entity.motion_y`, `entity.motion_z`, `entity.on_ground_flag`, `entity.is_dead`, `entity.riding_entity`, `entity.bounding_box` (1.7.10 only)
  - `item_stack.stack_size`
  - `player.inventory`, `player.capabilities`, `player.is_using_item`, `player.get_item_in_use_count`
  - `multi_player_game_mode.current_game_type`, `multi_player_game_mode.is_hitting_block`
  - `hit_result.type_of_hit`, `hit_result.hit_vec`, `hit_result.entity_hit`, `hit_result.side_hit`, `hit_result.block_x` (1.7.10 only), `hit_result.block_y` (1.7.10 only), `hit_result.block_z` (1.7.10 only), `hit_result.get_block_pos` (1.8+)
  - `potion.potion_types`, `potion.get_name`
  - `enchantment.enchantments_list`, `enchantment.get_name`
  - `material.air`, `material.is_liquid`, `material.is_replaceable`
  - `delta_tracker_timer.timer_speed`
  - `options.mouse_sensitivity`, `options.fov_setting`, `options.gamma_setting`
  - `entity_list.get_entity_string`
  - `enchantment_helper.get_enchantments`
  - `inventory.get_item_stack`
  - `local_player.drop_one_item`, `local_player.send_chat_message`
  - `block.get_material`, `block.is_replaceable` (1.8+), `block.get_collision_bounding_box` (1.8+), `block.get_collision_bounding_box_from_pool` (1.7.10 only)
  - `user.get_player_id`
  - `attribute.get_attribute_unlocalized_name`

---

## Common symbols (all ten configurations)

Mojang class paths are relative to `net/minecraft/` (`com/mojang/` for `blaze3d`). An arrow (`→`)
indicates a Mojang rename between `1.21` and `1.21.11` under the same semantic identifier. Classes
with `—` have no directly accessed members (used as declaring, parameter, or `instanceof` types).

| Id | Mojang class | Members |
| --- | --- | --- |
| `minecraft.client` | `client/Minecraft` | `player`, `level`, `gameMode`, `gameRenderer`, `hitResult`, `options`, `screen`, `rightClickDelay`, `missTime`, `timer`→`deltaTracker`, `mouseHandler`, `getInstance()`, `getUser()`, `tick()`, `getConnection()`, `getWindow()` |
| `minecraft.blockable_event_loop` | `util/thread/BlockableEventLoop` | `execute()`, `isSameThread()` |
| `minecraft.user` | `client/User` | `getName()`, `getProfileId()` |
| `minecraft.entity` | `world/entity/Entity` | `xo`, `yo`, `zo`, `tickCount`, `yRot`, `xRot`, `yRotO`, `xRotO`, `getId()`, `getUUID()`, `getType()`, `getX()`, `getY()`, `getZ()`, `getYRot()`, `getXRot()`, `setYRot()`, `setXRot()`, `getDeltaMovement()`, `setDeltaMovement()`, `isAlive()`, `isRemoved()`, `onGround()`, `getBoundingBox()`, `getEyeHeight()`, `isShiftKeyDown()`, `isSprinting()`, `isSwimming()`, `isInvisible()`, `isCurrentlyGlowing()`, `getCustomName()`, `getVehicle()`, `setPos()`, `setOnGround()`, `getPositionCodec()` |
| `minecraft.entity_type` | `world/entity/EntityType` | `getDescriptionId()` |
| `minecraft.living_entity` | `world/entity/LivingEntity` | `hurtTime`, `getHealth()`, `getMaxHealth()`, `isFallFlying()`, `getItemBySlot()`, `getAbsorptionAmount()`, `isUsingItem()`, `getUseItemRemainingTicks()`, `getMainHandItem()`, `getActiveEffects()`, `getAttributes()`, `swing()` |
| `minecraft.player` | `world/entity/player/Player` | `containerMenu`, `getInventory()`, `getGameProfile()`, `getFoodData()`, `getAbilities()`, `getAttackStrengthScale()`, `getCooldowns()` |
| `minecraft.local_player` | `client/player/LocalPlayer` | `sendPosition()`, `setSprinting()`, `drop()`, `respawn()` |
| `minecraft.inventory` | `world/entity/player/Inventory` | `selected`, `getItem()`, `getContainerSize()` |
| `minecraft.item_stack` | `world/item/ItemStack` | `isEmpty()`, `getCount()`, `getItem()`, `getDamageValue()`, `getMaxDamage()`, `getEnchantments()` |
| `minecraft.item` | `world/item/Item` | `getDescriptionId()` |
| `minecraft.level` | `world/level/Level` | `dimension()`, `getBlockState()`, `clip()` |
| `minecraft.client_level` | `client/multiplayer/ClientLevel` | `entitiesForRendering()`, `tickRateManager()`, `getEntity()` |
| `minecraft.resource_key` | `resources/ResourceKey` | `location()`→`identifier()` |
| `minecraft.resource_location` | `resources/ResourceLocation` | — |
| `minecraft.vec3` | `world/phys/Vec3` | `x`, `y`, `z`, `<init>(3)` |
| `minecraft.multi_player_game_mode` | `client/multiplayer/MultiPlayerGameMode` | `destroyProgress`, `handleInventoryMouseClick()`, `getPlayerMode()`, `isDestroying()`, `attack()`, `useItem()`, `useItemOn()`, `releaseUsingItem()`, `interact()`, `startDestroyBlock()`, `continueDestroyBlock()`, `stopDestroyBlock()` |
| `minecraft.abstract_container_menu` | `world/inventory/AbstractContainerMenu` | `containerId`, `slots`, `getCarried()` |
| `minecraft.click_type` | `world/inventory/ClickType` | `PICKUP`, `QUICK_MOVE`, `SWAP`, `THROW` |
| `minecraft.aabb` | `world/phys/AABB` | `minX`, `minY`, `minZ`, `maxX`, `maxY`, `maxZ` |
| `minecraft.component` | `network/chat/Component` | `getString()` |
| `minecraft.equipment_slot` | `world/entity/EquipmentSlot` | `MAINHAND`, `OFFHAND`, `FEET`, `LEGS`, `CHEST`, `HEAD` |
| `minecraft.food_data` | `world/food/FoodData` | `getFoodLevel()`, `getSaturationLevel()` |
| `minecraft.game_type` | `world/level/GameType` | `SURVIVAL`, `CREATIVE`, `ADVENTURE`, `SPECTATOR` |
| `minecraft.abilities` | `world/entity/player/Abilities` | `flying`, `mayfly`, `instabuild` |
| `minecraft.item_enchantments` | `world/item/enchantment/ItemEnchantments` | `entrySet()` |
| `minecraft.holder` | `core/Holder` | `getRegisteredName()` |
| `minecraft.game_renderer` | `client/renderer/GameRenderer` | `pick()`, `getMainCamera()` |
| `minecraft.hit_result` | `world/phys/HitResult` | `getType()`, `getLocation()` |
| `minecraft.hit_result_type` | `world/phys/HitResult$Type` | `MISS`, `BLOCK`, `ENTITY` |
| `minecraft.block_hit_result` | `world/phys/BlockHitResult` | `getBlockPos()`, `getDirection()`, `isInside()`, `<init>(4)` |
| `minecraft.block_pos` | `core/BlockPos` | `<init>(3)`, `getX()`, `getY()`, `getZ()` |
| `minecraft.direction` | `core/Direction` | `get3DDataValue()`, `from3DDataValue()` |
| `minecraft.entity_hit_result` | `world/phys/EntityHitResult` | `getEntity()` |
| `minecraft.vec3i` | `core/Vec3i` | — |
| `minecraft.block_state` | `world/level/block/state/BlockState` | `isAir()`, `canBeReplaced()`, `getCollisionShape()`, `getFluidState()`, `getBlock()` |
| `minecraft.block_state_base` | `world/level/block/state/BlockBehaviour$BlockStateBase` | — |
| `minecraft.block_getter` | `world/level/BlockGetter` | — |
| `minecraft.voxel_shape` | `world/phys/shapes/VoxelShape` | `isEmpty()` |
| `minecraft.fluid_state` | `world/level/material/FluidState` | `isEmpty()` |
| `minecraft.block` | `world/level/block/Block` | `getDescriptionId()` |
| `minecraft.block_behaviour` | `world/level/block/state/BlockBehaviour` | — |
| `minecraft.clip_context` | `world/level/ClipContext` | `<init>(5)` |
| `minecraft.clip_context_block` | `world/level/ClipContext$Block` | `COLLIDER`, `OUTLINE` |
| `minecraft.clip_context_fluid` | `world/level/ClipContext$Fluid` | `NONE`, `ANY` |
| `minecraft.camera` | `client/Camera` | `getPosition()`→`position()`, `getYRot()`→`yRot()`, `getXRot()`→`xRot()`, `isDetached()` |
| `minecraft.options` | `client/Options` | `keyAttack`, `keyUse`, `keyUp`, `keyDown`, `keyLeft`, `keyRight`, `keyJump`, `keyShift`, `keySprint`, `keyDrop`, `keySwapOffhand`, `keyHotbarSlots`, `fov()`, `gamma()`, `sensitivity()` |
| `minecraft.option_instance` | `client/OptionInstance` | `value`, `get()` |
| `minecraft.screen` | `client/gui/screens/Screen` | — |
| `minecraft.chat_screen` | `client/gui/screens/ChatScreen` | — |
| `minecraft.inventory_screen` | `client/gui/screens/inventory/InventoryScreen` | — |
| `minecraft.creative_mode_inventory_screen` | `client/gui/screens/inventory/CreativeModeInventoryScreen` | — |
| `minecraft.abstract_container_screen` | `client/gui/screens/inventory/AbstractContainerScreen` | — |
| `minecraft.non_null_list` | `core/NonNullList` | — |
| `minecraft.slot` | `world/inventory/Slot` | `getItem()` |
| `minecraft.mob_effect_instance` | `world/effect/MobEffectInstance` | `getEffect()`, `getAmplifier()`, `getDuration()` |
| `minecraft.attribute_map` | `world/entity/ai/attributes/AttributeMap` | `attributes` |
| `minecraft.attribute_instance` | `world/entity/ai/attributes/AttributeInstance` | `getAttribute()`, `getBaseValue()`, `getValue()`, `setBaseValue()` |
| `minecraft.client_packet_listener` | `client/multiplayer/ClientPacketListener` | `getOnlinePlayers()`, `sendChat()`, `sendCommand()`, `send()`, `handleSetEntityMotion()`, `handleTeleportEntity()`, `handleMoveEntity()` |
| `minecraft.player_info` | `client/multiplayer/PlayerInfo` | `getProfile()`, `getLatency()`, `getGameMode()`, `getTabListDisplayName()` |
| `minecraft.key_mapping` | `client/KeyMapping` | `clickCount`, `isDown`, `key`, `isDown()`, `setDown()` |
| `minecraft.input_constants_key` | `blaze3d/platform/InputConstants$Key` | `getValue()`, `getType()` |
| `minecraft.input_constants_type` | `blaze3d/platform/InputConstants$Type` | `MOUSE` |
| `minecraft.window` | `blaze3d/platform/Window` | `getWindow()`→`handle()` |
| `minecraft.item_cooldowns` | `world/item/ItemCooldowns` | — |
| `minecraft.delta_tracker_timer` | `client/DeltaTracker$Timer` | `msPerTick` |
| `minecraft.tick_rate_manager` | `world/TickRateManager` | `tickrate()`, `setTickRate()` |
| `minecraft.mouse_handler` | `client/MouseHandler` | `accumulatedDX`, `accumulatedDY`, `turnPlayer()` |
| `minecraft.interaction_hand` | `world/InteractionHand` | `MAIN_HAND`, `OFF_HAND` |
| `minecraft.interaction_result` | `world/InteractionResult` | — |
| `minecraft.client_common_packet_listener_impl` | `client/multiplayer/ClientCommonPacketListenerImpl` | — |
| `minecraft.packet` | `network/protocol/Packet` | — |
| `minecraft.set_entity_motion_packet` | `network/protocol/game/ClientboundSetEntityMotionPacket` | `getId()`, `<init>(2)` |
| `minecraft.teleport_entity_packet` | `network/protocol/game/ClientboundTeleportEntityPacket` | `getId()`→`id()`, `isOnGround()`→`onGround()` |
| `minecraft.move_entity_packet` | `network/protocol/game/ClientboundMoveEntityPacket` | `getEntity()`, `getXa()`, `getYa()`, `getZa()`, `hasPosition()`, `hasRotation()`, `isOnGround()` |
| `minecraft.vec_delta_codec` | `network/protocol/game/VecDeltaCodec` | `decode()` |
| `minecraft.move_player_packet` | `network/protocol/game/ServerboundMovePlayerPacket` | `x`, `y`, `z`, `yRot`, `xRot`, `onGround`, `hasPos`, `hasRot` |
