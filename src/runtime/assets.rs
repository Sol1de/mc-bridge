//! Centralized embedded bytecode for Java helpers built from `java/src/*.java`.
//!
//! Paths are relative to this file (not `CARGO_MANIFEST_DIR`) so `tests/java21-host`,
//! which compiles internal modules via `#[path = ...]`, resolves the same files.

pub(crate) const BRIDGE_TRANSFORM: &[u8] =
    include_bytes!("../../java/bytecode/BridgeTransform.class");
pub(crate) const BRIDGE_TRANSFORM_HOOK_ADVICE: &[u8] =
    include_bytes!("../../java/bytecode/BridgeTransform$HookAdvice.class");
pub(crate) const BRIDGE_TRANSFORM_SPEC: &[u8] =
    include_bytes!("../../java/bytecode/BridgeTransform$Spec.class");
pub(crate) const GAME_TASK: &[u8] = include_bytes!("../../java/bytecode/GameTask.class");
pub(crate) const MC_BRIDGE_HOOKS: &[u8] = include_bytes!("../../java/bytecode/McBridgeHooks.class");
pub(crate) const MC_BRIDGE_TIMING: &[u8] =
    include_bytes!("../../java/bytecode/McBridgeTiming.class");
