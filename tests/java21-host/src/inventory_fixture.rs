use jni::sys::{JNIEnv, jboolean, jclass, jint};
use mc_bridge::{Bridge, BridgeError, ClickAction, ScreenKind, Session};

/// # Safety
/// Called only by PlayerFixture with its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkInventory(
    _: *mut JNIEnv,
    _: jclass,
    stage: jint,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let session = unsafe { Bridge::connect() }.expect("connect inventory fixture");
        match stage {
            // Stage 0: out of world (no player, title screen open)
            0 => {
                assert_eq!(session.screen().unwrap(), ScreenKind::Other);
                assert_eq!(session.inventory().unwrap(), None);
                assert_eq!(session.select_hotbar_slot(0).unwrap(), None);
                assert_eq!(session.menu().unwrap(), None);
                assert_eq!(
                    session.click_slot(0, 0, ClickAction::Pickup).unwrap(),
                    None
                );
                assert_eq!(session.drop(false).unwrap(), None);
                check_invalid_arguments(&session);
            }
            // Stage 1: in world, no screen, test inventory read, hotbar selection, and drop
            1 => {
                assert_eq!(session.screen().unwrap(), ScreenKind::None);
                check_invalid_arguments(&session);

                let inv = session.inventory().unwrap().unwrap();
                assert_eq!(inv.selected_hotbar_slot, 2);
                assert_eq!(inv.main[0].as_ref().unwrap().count, 1);
                assert_eq!(
                    inv.main[0].as_ref().unwrap().item_id,
                    "item.minecraft.diamond_sword"
                );
                assert_eq!(inv.main[2].as_ref().unwrap().count, 5);
                assert_eq!(inv.main[35].as_ref().unwrap().count, 12);
                assert_eq!(inv.main[1], None);
                assert_eq!(inv.armor[0].as_ref().unwrap().count, 2);
                assert!(inv.armor[1..].iter().all(Option::is_none));
                assert_eq!(inv.offhand.as_ref().unwrap().count, 3);

                // Drop one item from selected slot 2 (5 -> 4), then entire stack (4 -> None).
                assert_eq!(session.drop(false).unwrap(), Some(()));
                assert_eq!(
                    session.inventory().unwrap().unwrap().main[2]
                        .as_ref()
                        .unwrap()
                        .count,
                    4
                );
                assert_eq!(session.drop(true).unwrap(), Some(()));
                assert_eq!(session.inventory().unwrap().unwrap().main[2], None);

                // Select hotbar slot 5.
                assert_eq!(session.select_hotbar_slot(5).unwrap(), Some(()));
                assert_eq!(
                    session.inventory().unwrap().unwrap().selected_hotbar_slot,
                    5
                );
            }
            // Stage 2: ChatScreen
            2 => assert_eq!(session.screen().unwrap(), ScreenKind::Chat),
            // Stage 3: InventoryScreen (subclass of AbstractContainerScreen)
            3 => assert_eq!(session.screen().unwrap(), ScreenKind::Inventory),
            // Stage 4: CreativeModeInventoryScreen (subclass of AbstractContainerScreen)
            4 => assert_eq!(session.screen().unwrap(), ScreenKind::Inventory),
            // Stage 5: Chest (AbstractContainerScreen) open with containerMenu; also verifies
            // inventory() reads armor & offhand independently of the open container screen.
            5 => {
                assert_eq!(session.screen().unwrap(), ScreenKind::Container);

                let inv = session.inventory().unwrap().unwrap();
                assert_eq!(inv.armor[0].as_ref().unwrap().count, 2);
                assert_eq!(inv.offhand.as_ref().unwrap().count, 3);

                let menu = session.menu().unwrap().unwrap();
                assert_eq!(menu.container_id, 7);
                assert_eq!(menu.slots.len(), 3);
                assert_eq!(menu.slots[0].as_ref().unwrap().count, 9);
                assert_eq!(menu.slots[1], None);
                assert_eq!(menu.slots[2].as_ref().unwrap().count, 4);
                assert_eq!(menu.carried, None);

                // Out-of-bounds slot index for the open menu (size == 3).
                assert!(matches!(
                    session.click_slot(3, 0, ClickAction::Pickup),
                    Err(BridgeError::InvalidArgument {
                        argument: "slot",
                        ..
                    })
                ));

                // Synchronized pickup from slot 0 -> carried, then place into slot 1.
                assert_eq!(
                    session.click_slot(0, 0, ClickAction::Pickup).unwrap(),
                    Some(())
                );
                let after_pick = session.menu().unwrap().unwrap();
                assert_eq!(after_pick.slots[0], None);
                assert_eq!(after_pick.carried.as_ref().unwrap().count, 9);

                assert_eq!(
                    session.click_slot(1, 0, ClickAction::Pickup).unwrap(),
                    Some(())
                );
                let after_place = session.menu().unwrap().unwrap();
                assert_eq!(after_place.slots[1].as_ref().unwrap().count, 9);
                assert_eq!(after_place.carried, None);

                // Swap with offhand button (40) is accepted and forwarded to the game handler.
                assert_eq!(
                    session.click_slot(1, 40, ClickAction::Swap).unwrap(),
                    Some(())
                );
            }
            // Stage 6: Null containerMenu state (invalid/absent menu)
            6 => {
                assert_eq!(session.menu().unwrap(), None);
                assert_eq!(
                    session.click_slot(0, 0, ClickAction::Pickup).unwrap(),
                    None
                );
            }
            _ => panic!("unknown inventory fixture stage"),
        }
        session.disconnect().unwrap();
    })
    .is_ok()
    .into()
}

fn check_invalid_arguments(session: &Session) {
    assert!(matches!(
        session.select_hotbar_slot(9),
        Err(BridgeError::InvalidArgument {
            argument: "slot",
            ..
        })
    ));
    for invalid in [
        session.click_slot(-1, 0, ClickAction::Pickup),
        session.click_slot(0, 2, ClickAction::Pickup),
        session.click_slot(0, 2, ClickAction::QuickMove),
        session.click_slot(0, 2, ClickAction::Throw),
        session.click_slot(0, 9, ClickAction::Swap),
        session.click_slot(0, 41, ClickAction::Swap),
    ] {
        assert!(matches!(invalid, Err(BridgeError::InvalidArgument { .. })));
    }
}
