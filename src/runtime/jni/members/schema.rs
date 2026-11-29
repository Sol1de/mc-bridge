use super::{resolve_class_mapping, signature_mismatch};
use crate::Result;
use mc_mappings::{ResolvedMember, Selection};

/// Semantic symbols with version-specific JVM descriptors.
pub(crate) const SYM_ENTITY_FALL_DISTANCE: &str = "minecraft.entity.fall_distance";
pub(crate) const SYM_GAME_RENDERER_GET_FOV: &str = "minecraft.game_renderer.get_fov";
pub(crate) const SYM_ITEM_COOLDOWNS_GET_PERCENT: &str =
    "minecraft.item_cooldowns.get_cooldown_percent";
pub(crate) const SYM_ITEM_STACK_GET_ITEM: &str = "minecraft.item_stack.get_item";
pub(crate) const SYM_MOVE_ENTITY_PACKET_GET_Y_ROT: &str = "minecraft.move_entity_packet.get_y_rot";
pub(crate) const SYM_MOVE_ENTITY_PACKET_GET_X_ROT: &str = "minecraft.move_entity_packet.get_x_rot";

const SYM_CAMERA: &str = "minecraft.camera";
const SYM_ITEM: &str = "minecraft.item";
const SYM_ITEM_STACK: &str = "minecraft.item_stack";

/// Descriptor-driven variant for `minecraft.entity.fall_distance`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FallDistanceType {
    Float,
    Double,
}

/// Descriptor-driven variant for `minecraft.game_renderer.get_fov`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FovReturnType {
    Double,
    Float,
}

/// Descriptor-driven variant for `minecraft.item_cooldowns.get_cooldown_percent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CooldownPercentArg {
    Item,
    ItemStack,
}

/// Descriptor-driven variant for `minecraft.move_entity_packet.get_y_rot` / `get_x_rot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoveEntityRotType {
    Byte,
    Float,
}

/// Converts a Minecraft 1.21 packed packet rotation byte into degrees (matches `Mth.unpackDegrees`).
pub(crate) fn unpack_packet_degrees(packed: i8) -> f32 {
    (i32::from(packed) * 360) as f32 / 256.0
}

pub(crate) fn classify_fall_distance(member: &ResolvedMember<'_>) -> Result<FallDistanceType> {
    if member.is_static {
        return Err(signature_mismatch(
            SYM_ENTITY_FALL_DISTANCE,
            "expected instance field, resolved static field",
        ));
    }
    match member.descriptor.as_str() {
        "F" => Ok(FallDistanceType::Float),
        "D" => Ok(FallDistanceType::Double),
        _ => Err(signature_mismatch(
            SYM_ENTITY_FALL_DISTANCE,
            "expected float (F) or double (D) field descriptor",
        )),
    }
}

pub(crate) fn classify_get_fov(
    selection: Selection<'_>,
    member: &ResolvedMember<'_>,
) -> Result<FovReturnType> {
    if member.is_static {
        return Err(signature_mismatch(
            SYM_GAME_RENDERER_GET_FOV,
            "expected instance method, resolved static method",
        ));
    }
    let camera_runtime = resolve_class_mapping(selection, SYM_CAMERA)?;
    let expected_double = format!("(L{camera_runtime};FZ)D");
    let expected_float = format!("(L{camera_runtime};FZ)F");
    if member.descriptor == expected_double {
        Ok(FovReturnType::Double)
    } else if member.descriptor == expected_float {
        Ok(FovReturnType::Float)
    } else {
        Err(signature_mismatch(
            SYM_GAME_RENDERER_GET_FOV,
            "expected (Camera, float, boolean) -> double|float method descriptor",
        ))
    }
}

pub(crate) fn classify_cooldown_percent(
    selection: Selection<'_>,
    member: &ResolvedMember<'_>,
) -> Result<CooldownPercentArg> {
    if member.is_static {
        return Err(signature_mismatch(
            SYM_ITEM_COOLDOWNS_GET_PERCENT,
            "expected instance method, resolved static method",
        ));
    }
    let item_runtime = resolve_class_mapping(selection, SYM_ITEM)?;
    let item_stack_runtime = resolve_class_mapping(selection, SYM_ITEM_STACK)?;
    let expected_item = format!("(L{item_runtime};F)F");
    let expected_item_stack = format!("(L{item_stack_runtime};F)F");
    if member.descriptor == expected_item {
        Ok(CooldownPercentArg::Item)
    } else if member.descriptor == expected_item_stack {
        Ok(CooldownPercentArg::ItemStack)
    } else {
        Err(signature_mismatch(
            SYM_ITEM_COOLDOWNS_GET_PERCENT,
            "expected (Item|ItemStack, float) -> float method descriptor",
        ))
    }
}

pub(crate) fn classify_move_entity_rot(
    symbol: &str,
    member: &ResolvedMember<'_>,
) -> Result<MoveEntityRotType> {
    if member.is_static {
        return Err(signature_mismatch(
            symbol,
            "expected instance method, resolved static method",
        ));
    }
    match member.descriptor.as_str() {
        "()B" => Ok(MoveEntityRotType::Byte),
        "()F" => Ok(MoveEntityRotType::Float),
        _ => Err(signature_mismatch(
            symbol,
            "expected () -> byte|float method descriptor",
        )),
    }
}
