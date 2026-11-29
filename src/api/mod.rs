pub(crate) mod actions;
pub(crate) mod client_state;
pub(crate) mod environment;
pub(crate) mod hooks;
pub(crate) mod input;
pub(crate) mod inventory;
pub(crate) mod packets;
pub(crate) mod player;
pub(crate) mod session;
pub(crate) mod world;

pub(crate) mod prelude {
    pub use super::actions::Hand;
    pub use super::client_state::{Attribute, Camera, Effect, GameOptions};
    pub use super::environment::Environment;
    pub use super::hooks::{Frame, GameTick, Subscription};
    pub use super::input::Key;
    pub use super::inventory::{ClickAction, InventorySnapshot, MenuSnapshot, ScreenKind};
    pub use super::packets::{PacketDecision, PacketEvent, PacketKind};
    pub use super::player::{
        Aabb, EntitySnapshot, EquipmentInfo, GameMode, ItemStackInfo, PlayerSnapshot, Rotation,
        Vec3,
    };
    pub use super::session::{Bridge, Session, SessionState, UserInfo};
    pub use super::world::{
        BlockPos, BlockSample, Direction, EntityHandle, Hit, TabEntry, WorldGeneration, WorldInfo,
    };
}
