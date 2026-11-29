//! Minecraft façade for native code running inside a Java 21 JVM on Windows x64.
//!
//! Built exclusively on [`jvm_link`] for JVM discovery and JNI scopes, and
//! [`mc_mappings`] for runtime symbol resolution. Public APIs expose owned Rust
//! values only (no JNI handles or obfuscated names).

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
compile_error!("mc-bridge targets Windows x64 only.");

mod actions;
mod bytecode;
mod client_state;
mod dispatch;
mod environment;
mod error;
mod hooks;
mod input;
mod inventory;
mod mapped;
mod members;
mod packets;
mod player;
mod session;
mod timing_hooks;
mod world;

pub use actions::Hand;
pub use client_state::{Attribute, Camera, Effect, GameOptions};
pub use environment::Environment;
pub use error::{BridgeError, Result};
pub use hooks::{Frame, GameTick, Subscription};
pub use input::Key;
pub use inventory::{ClickAction, InventorySnapshot, MenuSnapshot, ScreenKind};
pub use mc_mappings::{Launcher, Loader};
pub use packets::{PacketDecision, PacketEvent, PacketKind};
pub use player::{
    Aabb, EntitySnapshot, EquipmentInfo, GameMode, ItemStackInfo, PlayerSnapshot, Rotation, Vec3,
};
pub use session::{Bridge, Session, SessionState, UserInfo};
pub use world::{
    BlockPos, BlockSample, Direction, EntityHandle, Hit, TabEntry, WorldGeneration, WorldInfo,
};
