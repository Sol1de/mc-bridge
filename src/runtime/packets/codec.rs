use crate::{
    BridgeError, PacketDecision, PacketEvent, Result, Rotation, Vec3,
    runtime::{
        hooks::registry::InterceptKind,
        jni::{mapped::Mapped, members::unpack_packet_degrees},
        world_cache::new_vec3,
    },
};
use jvm_link::jni::{
    objects::{JObject, JValue},
    signature::{JavaType, Primitive},
};
pub(super) fn combine_decision(a: PacketDecision, b: PacketDecision) -> PacketDecision {
    match (a, b) {
        (PacketDecision::Drop, _) | (_, PacketDecision::Drop) => PacketDecision::Drop,
        (PacketDecision::Hold, _) | (_, PacketDecision::Hold) => PacketDecision::Hold,
        _ => PacketDecision::Pass,
    }
}

fn vec_bits(v: &Vec3) -> [u64; 3] {
    [v.x, v.y, v.z].map(f64::to_bits)
}

fn rot_bits(r: &Rotation) -> [u32; 2] {
    [r.yaw, r.pitch].map(f32::to_bits)
}

/// Bitwise equality so a server-sent `NaN` left untouched by callbacks counts as unchanged.
pub(super) fn same_event(a: &PacketEvent, b: &PacketEvent) -> bool {
    match (a, b) {
        (
            PacketEvent::EntityMotion {
                entity_id: id_a,
                velocity: vel_a,
            },
            PacketEvent::EntityMotion {
                entity_id: id_b,
                velocity: vel_b,
            },
        ) => id_a == id_b && vec_bits(vel_a) == vec_bits(vel_b),
        (
            PacketEvent::EntityPosition {
                entity_id: id_a,
                position: pos_a,
                rotation: rot_a,
                on_ground: g_a,
                teleport: tp_a,
            },
            PacketEvent::EntityPosition {
                entity_id: id_b,
                position: pos_b,
                rotation: rot_b,
                on_ground: g_b,
                teleport: tp_b,
            },
        ) => {
            (id_a, vec_bits(pos_a), rot_bits(rot_a), g_a, tp_a)
                == (id_b, vec_bits(pos_b), rot_bits(rot_b), g_b, tp_b)
        }
        (
            PacketEvent::MovePlayer {
                position: pos_a,
                rotation: rot_a,
                on_ground: g_a,
            },
            PacketEvent::MovePlayer {
                position: pos_b,
                rotation: rot_b,
                on_ground: g_b,
            },
        ) => {
            pos_a.as_ref().map(vec_bits) == pos_b.as_ref().map(vec_bits)
                && rot_a.as_ref().map(rot_bits) == rot_b.as_ref().map(rot_bits)
                && g_a == g_b
        }
        _ => false,
    }
}

pub(super) fn validate_mutation(orig: &PacketEvent, mutated: &PacketEvent) -> Result<()> {
    // apply_mutation writes only the mutable parts; anything else would reach later
    // subscribers but never the game. Floats compare bitwise so a NaN sent by the server and
    // left alone by the callback still counts as unchanged.
    match (orig, mutated) {
        (
            PacketEvent::EntityMotion {
                entity_id: id,
                velocity: orig_vel,
            },
            PacketEvent::EntityMotion {
                entity_id,
                velocity,
            },
        ) => {
            if vec_bits(velocity) != vec_bits(orig_vel)
                && (!velocity.x.is_finite() || !velocity.y.is_finite() || !velocity.z.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "velocity",
                    reason: "must be finite",
                });
            }
            if entity_id != id {
                return Err(BridgeError::invalid("entity_id", "is read-only"));
            }
            Ok(())
        }
        (
            PacketEvent::EntityPosition {
                entity_id: id,
                position: pos,
                rotation: rot,
                on_ground: ground,
                teleport: tp,
            },
            PacketEvent::EntityPosition {
                entity_id,
                position,
                rotation,
                on_ground,
                teleport,
            },
        ) => {
            if (id, vec_bits(pos), rot_bits(rot), ground, tp)
                != (
                    entity_id,
                    vec_bits(position),
                    rot_bits(rotation),
                    on_ground,
                    teleport,
                )
            {
                return Err(BridgeError::invalid(
                    "event",
                    "entity position is read-only",
                ));
            }
            Ok(())
        }
        (
            PacketEvent::MovePlayer {
                position: orig_pos,
                rotation: orig_rot,
                ..
            },
            PacketEvent::MovePlayer {
                position, rotation, ..
            },
        ) => {
            if let Some(pos) = position
                && orig_pos.as_ref().map(vec_bits) != Some(vec_bits(pos))
                && (!pos.x.is_finite() || !pos.y.is_finite() || !pos.z.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "position",
                    reason: "must be finite",
                });
            }
            if let Some(rot) = rotation
                && orig_rot.as_ref().map(rot_bits) != Some(rot_bits(rot))
                && (!rot.yaw.is_finite() || !rot.pitch.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "rotation",
                    reason: "angles must be finite",
                });
            }
            if orig_pos.is_some() != position.is_some() || orig_rot.is_some() != rotation.is_some()
            {
                return Err(BridgeError::invalid(
                    "event",
                    "absent parts must stay absent",
                ));
            }
            Ok(())
        }
        _ => Err(BridgeError::InvalidArgument {
            argument: "event",
            reason: "packet event variant cannot be changed",
        }),
    }
}

pub(super) fn apply_mutation<'local>(
    game: &mut Mapped<'_, 'local>,
    packet: &JObject<'_>,
    orig: &PacketEvent,
    mutated: &PacketEvent,
    (has_pos, has_rot): (bool, bool),
) -> Result<Option<JObject<'local>>> {
    match (orig, mutated) {
        (
            PacketEvent::EntityMotion {
                entity_id,
                velocity: orig_vel,
            },
            PacketEvent::EntityMotion { velocity, .. },
        ) => {
            if vec_bits(velocity) == vec_bits(orig_vel) {
                return Ok(None);
            }
            let vec = new_vec3(game, *velocity)?;
            let pkt_args = [
                JValue::Int(*entity_id).as_jni(),
                JValue::Object(&vec).as_jni(),
            ];
            let new_pkt = game.construct(
                "minecraft.set_entity_motion_packet.new",
                &[JavaType::Primitive(Primitive::Int), JavaType::Object],
                &pkt_args,
            );
            game.env.delete_local_ref(vec);
            new_pkt.map(Some)
        }
        (
            PacketEvent::MovePlayer {
                position: orig_pos,
                rotation: orig_rot,
                on_ground: orig_ground,
            },
            PacketEvent::MovePlayer {
                position,
                rotation,
                on_ground,
            },
        ) => {
            if has_pos
                && let Some(pos) = position
                && Some(vec_bits(pos)) != orig_pos.as_ref().map(vec_bits)
            {
                game.write_fields(
                    packet,
                    Primitive::Double,
                    [
                        ("minecraft.move_player_packet.x", pos.x.into()),
                        ("minecraft.move_player_packet.y", pos.y.into()),
                        ("minecraft.move_player_packet.z", pos.z.into()),
                    ],
                )?;
            }
            if has_rot
                && let Some(rot) = rotation
                && Some(rot_bits(rot)) != orig_rot.as_ref().map(rot_bits)
            {
                game.write_fields(
                    packet,
                    Primitive::Float,
                    [
                        ("minecraft.move_player_packet.y_rot", rot.yaw.into()),
                        ("minecraft.move_player_packet.x_rot", rot.pitch.into()),
                    ],
                )?;
            }
            if on_ground != orig_ground {
                game.write_fields(
                    packet,
                    Primitive::Boolean,
                    [(
                        "minecraft.move_player_packet.on_ground",
                        (*on_ground).into(),
                    )],
                )?;
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

pub(super) fn decode_packet(
    game: &mut Mapped<'_, '_>,
    client: &JObject<'_>,
    kind: InterceptKind,
    packet: &JObject<'_>,
) -> Result<Option<(PacketEvent, (bool, bool))>> {
    match kind {
        InterceptKind::EntityMotion => {
            let entity_id = game.call_int(packet, "minecraft.set_entity_motion_packet.get_id")?;
            let velocity = if game
                .members
                .is_symbol_in_version("minecraft.set_entity_motion_packet.get_movement")
            {
                let mov =
                    game.call_object(packet, "minecraft.set_entity_motion_packet.get_movement")?;
                game.vec3(&mov)?
            } else {
                Vec3 {
                    x: game.call_double(packet, "minecraft.set_entity_motion_packet.get_xa")?,
                    y: game.call_double(packet, "minecraft.set_entity_motion_packet.get_ya")?,
                    z: game.call_double(packet, "minecraft.set_entity_motion_packet.get_za")?,
                }
            };
            Ok(Some((
                PacketEvent::EntityMotion {
                    entity_id,
                    velocity,
                },
                (false, false),
            )))
        }
        InterceptKind::TeleportEntity => {
            let entity_id = game.call_int(packet, "minecraft.teleport_entity_packet.get_id")?;
            let on_ground =
                game.call_bool(packet, "minecraft.teleport_entity_packet.is_on_ground")?;
            let (position, rotation) = if game
                .members
                .is_symbol_in_version("minecraft.teleport_entity_packet.change")
            {
                let change = game.call_object(packet, "minecraft.teleport_entity_packet.change")?;
                let pos_obj =
                    game.call_object(&change, "minecraft.position_move_rotation.position")?;
                let mut pos = game.vec3(&pos_obj)?;
                let mut yaw = game.call_float(&change, "minecraft.position_move_rotation.y_rot")?;
                let mut pitch =
                    game.call_float(&change, "minecraft.position_move_rotation.x_rot")?;
                let relatives =
                    game.call_object(packet, "minecraft.teleport_entity_packet.relatives")?;
                if !relatives.is_null() {
                    let level = game.field_object(client, "minecraft.client.level")?;
                    if !level.is_null() {
                        let entity = game.call_object_args(
                            &level,
                            "minecraft.client_level.get_entity",
                            &[JavaType::Primitive(Primitive::Int)],
                            &[JValue::Int(entity_id)],
                        )?;
                        if !entity.is_null() {
                            game.each(&relatives, 8, |game, rel| {
                                let name =
                                    game.external_object(rel, c"name", "()Ljava/lang/String;")?;
                                match game.string(name)?.as_str() {
                                    "X" => {
                                        pos.x +=
                                            game.call_double(&entity, "minecraft.entity.get_x")?
                                    }
                                    "Y" => {
                                        pos.y +=
                                            game.call_double(&entity, "minecraft.entity.get_y")?
                                    }
                                    "Z" => {
                                        pos.z +=
                                            game.call_double(&entity, "minecraft.entity.get_z")?
                                    }
                                    "Y_ROT" => {
                                        yaw +=
                                            game.call_float(&entity, "minecraft.entity.get_y_rot")?;
                                    }
                                    "X_ROT" => {
                                        pitch +=
                                            game.call_float(&entity, "minecraft.entity.get_x_rot")?;
                                    }
                                    _ => {}
                                }
                                Ok(())
                            })?;
                        }
                    }
                }
                (pos, Rotation { yaw, pitch })
            } else {
                let pos = Vec3 {
                    x: game.call_double(packet, "minecraft.teleport_entity_packet.get_x")?,
                    y: game.call_double(packet, "minecraft.teleport_entity_packet.get_y")?,
                    z: game.call_double(packet, "minecraft.teleport_entity_packet.get_z")?,
                };
                let yaw = unpack_packet_degrees(
                    game.call_byte(packet, "minecraft.teleport_entity_packet.get_y_rot")?,
                );
                let pitch = unpack_packet_degrees(
                    game.call_byte(packet, "minecraft.teleport_entity_packet.get_x_rot")?,
                );
                (pos, Rotation { yaw, pitch })
            };
            Ok(Some((
                PacketEvent::EntityPosition {
                    entity_id,
                    position,
                    rotation,
                    on_ground,
                    teleport: true,
                },
                (false, false),
            )))
        }
        InterceptKind::MoveEntity => {
            let level = game.field_object(client, "minecraft.client.level")?;
            if level.is_null() {
                return Ok(None);
            }
            let entity = game.call_object_args(
                packet,
                "minecraft.move_entity_packet.get_entity",
                &[JavaType::Object],
                &[JValue::from(&level)],
            )?;
            if entity.is_null() {
                return Ok(None);
            }
            let entity_id = game.call_int(&entity, "minecraft.entity.get_id")?;
            let has_pos = game.call_bool(packet, "minecraft.move_entity_packet.has_position")?;
            let position = if has_pos {
                let codec = game.call_object(&entity, "minecraft.entity.get_position_codec")?;
                let xa = i64::from(game.call_short(packet, "minecraft.move_entity_packet.get_xa")?);
                let ya = i64::from(game.call_short(packet, "minecraft.move_entity_packet.get_ya")?);
                let za = i64::from(game.call_short(packet, "minecraft.move_entity_packet.get_za")?);
                let decoded = game.call_object_args(
                    &codec,
                    "minecraft.vec_delta_codec.decode",
                    &[JavaType::Primitive(Primitive::Long); 3],
                    &[JValue::Long(xa), JValue::Long(ya), JValue::Long(za)],
                )?;
                game.vec3(&decoded)?
            } else {
                Vec3 {
                    x: game.call_double(&entity, "minecraft.entity.get_x")?,
                    y: game.call_double(&entity, "minecraft.entity.get_y")?,
                    z: game.call_double(&entity, "minecraft.entity.get_z")?,
                }
            };
            let has_rot = game.call_bool(packet, "minecraft.move_entity_packet.has_rotation")?;
            let rotation = if has_rot {
                Rotation {
                    yaw: game
                        .members
                        .call_move_entity_packet_y_rot(game.env, packet)?,
                    pitch: game
                        .members
                        .call_move_entity_packet_x_rot(game.env, packet)?,
                }
            } else {
                Rotation {
                    yaw: game.call_float(&entity, "minecraft.entity.get_y_rot")?,
                    pitch: game.call_float(&entity, "minecraft.entity.get_x_rot")?,
                }
            };
            let on_ground = game.call_bool(packet, "minecraft.move_entity_packet.is_on_ground")?;
            Ok(Some((
                PacketEvent::EntityPosition {
                    entity_id,
                    position,
                    rotation,
                    on_ground,
                    teleport: false,
                },
                (false, false),
            )))
        }
        InterceptKind::EntityPositionSync => {
            let entity_id = game.call_int(packet, "minecraft.entity_position_sync_packet.id")?;
            let values =
                game.call_object(packet, "minecraft.entity_position_sync_packet.values")?;
            let pos_obj = game.call_object(&values, "minecraft.position_move_rotation.position")?;
            let position = game.vec3(&pos_obj)?;
            let rotation = Rotation {
                yaw: game.call_float(&values, "minecraft.position_move_rotation.y_rot")?,
                pitch: game.call_float(&values, "minecraft.position_move_rotation.x_rot")?,
            };
            let on_ground =
                game.call_bool(packet, "minecraft.entity_position_sync_packet.on_ground")?;
            Ok(Some((
                PacketEvent::EntityPosition {
                    entity_id,
                    position,
                    rotation,
                    on_ground,
                    teleport: true,
                },
                (false, false),
            )))
        }
        InterceptKind::MovePlayerSend => {
            let has_pos = game.field_bool(packet, "minecraft.move_player_packet.has_pos")?;
            let has_rot = game.field_bool(packet, "minecraft.move_player_packet.has_rot")?;
            let position = if has_pos {
                Some(Vec3 {
                    x: game.field_double(packet, "minecraft.move_player_packet.x")?,
                    y: game.field_double(packet, "minecraft.move_player_packet.y")?,
                    z: game.field_double(packet, "minecraft.move_player_packet.z")?,
                })
            } else {
                None
            };
            let rotation = if has_rot {
                Some(Rotation {
                    yaw: game.field_float(packet, "minecraft.move_player_packet.y_rot")?,
                    pitch: game.field_float(packet, "minecraft.move_player_packet.x_rot")?,
                })
            } else {
                None
            };
            let on_ground = game.field_bool(packet, "minecraft.move_player_packet.on_ground")?;
            Ok(Some((
                PacketEvent::MovePlayer {
                    position,
                    rotation,
                    on_ground,
                },
                (has_pos, has_rot),
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_types_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<crate::PacketKind>();
        check::<PacketEvent>();
        check::<PacketDecision>();
    }

    #[test]
    fn mutation_validation_rejects_non_finite_and_variant_change() {
        let orig_motion = PacketEvent::EntityMotion {
            entity_id: 1,
            velocity: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
        };
        assert!(validate_mutation(&orig_motion, &orig_motion).is_ok());
        assert!(matches!(
            validate_mutation(
                &orig_motion,
                &PacketEvent::EntityMotion {
                    entity_id: 1,
                    velocity: Vec3 {
                        x: f64::NAN,
                        y: 0.0,
                        z: 0.0
                    }
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "velocity",
                ..
            })
        ));
        assert!(matches!(
            validate_mutation(
                &orig_motion,
                &PacketEvent::MovePlayer {
                    position: None,
                    rotation: None,
                    on_ground: true
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "event",
                ..
            })
        ));

        let orig_move = PacketEvent::MovePlayer {
            position: Some(Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            }),
            rotation: Some(Rotation {
                yaw: 0.0,
                pitch: 0.0,
            }),
            on_ground: false,
        };
        assert!(matches!(
            validate_mutation(
                &orig_move,
                &PacketEvent::MovePlayer {
                    position: Some(Vec3 {
                        x: f64::INFINITY,
                        y: 2.0,
                        z: 3.0
                    }),
                    rotation: None,
                    on_ground: false
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "position",
                ..
            })
        ));
        assert!(matches!(
            validate_mutation(
                &orig_move,
                &PacketEvent::MovePlayer {
                    position: None,
                    rotation: Some(Rotation {
                        yaw: f32::NAN,
                        pitch: 0.0
                    }),
                    on_ground: false
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "rotation",
                ..
            })
        ));

        // Read-only and absent parts cannot change: the game would never see the edit.
        assert!(matches!(
            validate_mutation(
                &orig_motion,
                &PacketEvent::EntityMotion {
                    entity_id: 2,
                    velocity: Vec3 {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0
                    }
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "entity_id",
                ..
            })
        ));
        let orig_position = PacketEvent::EntityPosition {
            entity_id: 1,
            position: Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            },
            rotation: Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            on_ground: true,
            teleport: false,
        };
        assert!(validate_mutation(&orig_position, &orig_position).is_ok());
        let mut moved = orig_position.clone();
        if let PacketEvent::EntityPosition { position, .. } = &mut moved {
            position.x = 0.0;
        }
        assert!(validate_mutation(&orig_position, &moved).is_err());
        // A NaN from the server that no callback touched is not an edit.
        let mut nan_position = orig_position.clone();
        if let PacketEvent::EntityPosition { position, .. } = &mut nan_position {
            position.y = f64::NAN;
        }
        assert!(validate_mutation(&nan_position, &nan_position.clone()).is_ok());
        assert!(same_event(&nan_position, &nan_position.clone()));
        let nan_motion = PacketEvent::EntityMotion {
            entity_id: 1,
            velocity: Vec3 {
                x: f64::NAN,
                y: 0.0,
                z: 0.0,
            },
        };
        assert!(validate_mutation(&nan_motion, &nan_motion.clone()).is_ok());
        assert!(same_event(&nan_motion, &nan_motion.clone()));
        let nan_move = PacketEvent::MovePlayer {
            position: Some(Vec3 {
                x: f64::NAN,
                y: 0.0,
                z: 0.0,
            }),
            rotation: Some(Rotation {
                yaw: f32::NAN,
                pitch: 0.0,
            }),
            on_ground: false,
        };
        assert!(validate_mutation(&nan_move, &nan_move.clone()).is_ok());
        assert!(same_event(&nan_move, &nan_move.clone()));
        let mut nan_move_changed = nan_move.clone();
        if let PacketEvent::MovePlayer { on_ground, .. } = &mut nan_move_changed {
            *on_ground = true;
        }
        assert!(!same_event(&nan_move, &nan_move_changed));
        let no_rot = PacketEvent::MovePlayer {
            position: None,
            rotation: None,
            on_ground: false,
        };
        assert!(
            validate_mutation(
                &no_rot,
                &PacketEvent::MovePlayer {
                    position: Some(Vec3 {
                        x: 1.0,
                        y: 2.0,
                        z: 3.0
                    }),
                    rotation: None,
                    on_ground: false
                }
            )
            .is_err()
        );
        assert!(
            validate_mutation(
                &no_rot,
                &PacketEvent::MovePlayer {
                    position: None,
                    rotation: None,
                    on_ground: true
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn decision_priority_drops_then_holds_then_passes() {
        assert_eq!(
            combine_decision(PacketDecision::Pass, PacketDecision::Hold),
            PacketDecision::Hold
        );
        assert_eq!(
            combine_decision(PacketDecision::Hold, PacketDecision::Drop),
            PacketDecision::Drop
        );
        assert_eq!(
            combine_decision(PacketDecision::Drop, PacketDecision::Pass),
            PacketDecision::Drop
        );
    }
}
