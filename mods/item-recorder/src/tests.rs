use crate::log::{Log, MORE, TAG, Way};
use crate::wire::{push_packet, split_batch};

// ---- throw recorder -----------------------------------------------------------------------------

/// One packet as a batch, encoded by Cinnabar's own codec.
fn encoded(id: u32, packet: &impl bedrock_protocol::wire::Encode) -> Vec<u8> {
    let mut body = Vec::new();
    packet
        .encode(&mut bedrock_protocol::wire::Writer::new(&mut body))
        .unwrap();
    let mut batch = Vec::new();
    push_packet(&mut batch, id, &body);
    batch
}

fn auth_input(rotation: [f32; 2], at: [f32; 3]) -> Vec<u8> {
    use bedrock_protocol::packets::PlayerAuthInput;
    let mut input = PlayerAuthInput::default();
    input.player_rotation = rotation.into();
    input.position = at.into();
    encoded(PlayerAuthInput::ID, &input)
}

fn add_actor(unique: i64, runtime: u64, kind: &str, at: [f32; 3], velocity: [f32; 3]) -> Vec<u8> {
    use bedrock_protocol::packets::AddActor;
    use bedrock_protocol::types::{ActorRuntimeID, ActorUniqueID};
    let mut actor = AddActor::default();
    actor.target_actor_id = ActorUniqueID(unique);
    actor.target_runtime_id = ActorRuntimeID(runtime);
    actor.actor_type = kind.into();
    actor.position = at.into();
    actor.velocity = velocity.into();
    encoded(AddActor::ID, &actor)
}

/// The packet a client sends when it uses the held item `id`.
fn use_item(id: i16) -> Vec<u8> {
    use bedrock_protocol::packets::InventoryTransaction;
    use bedrock_protocol::types::{InventoryTransactionPacketData, ItemUseInventoryTransaction};
    let mut used = ItemUseInventoryTransaction::default();
    used.item.id = bedrock_protocol::wire::I16LE(id);
    used.item.stack_size = bedrock_protocol::wire::U16LE(16);
    let packet = InventoryTransaction {
        transaction: InventoryTransactionPacketData::ItemUseInventoryTransaction(Box::new(used)),
        ..Default::default()
    };
    encoded(InventoryTransaction::ID, &packet)
}

/// The movement packet a client sends when it clicks a block with an item.
fn click_block(used: bedrock_protocol::types::ItemUseInventoryTransaction) -> Vec<u8> {
    use bedrock_protocol::enums::InputData;
    use bedrock_protocol::packets::PlayerAuthInput;
    let mut input = PlayerAuthInput::default();
    input.position = [0.5, 71.62, 0.5].into();
    input.input_data = vec![InputData::PerformItemInteraction];
    input.item_use_transaction = Some(
        bedrock_protocol::types::PackedItemUseLegacyInventoryTransaction {
            item_use_transaction: used,
            ..Default::default()
        },
    );
    encoded(PlayerAuthInput::ID, &input)
}

#[test]
fn using_a_pearl_records_its_flight() {
    use crate::flight::Flights;
    use bedrock_protocol::packets::{ItemRegistry, MoveActorDelta, RemoveActor};
    use bedrock_protocol::types::{ActorRuntimeID, ActorUniqueID, ItemData, MoveActorDeltaData};
    use bedrock_protocol::wire::{F32LE, I16LE};

    let mut flights = Flights::default();
    let feed = |flights: &mut Flights, way, batch: Vec<u8>| {
        flights.batch(way, &split_batch(&batch).unwrap())
    };
    let mut pearl = ItemData::default();
    pearl.item_name = "minecraft:ender_pearl".into();
    pearl.item_id = I16LE(422);
    feed(
        &mut flights,
        Way::FromServer,
        encoded(
            ItemRegistry::ID,
            &ItemRegistry {
                item_data: vec![pearl],
            },
        ),
    );

    // Another item's entity beside the player is not a pearl.
    feed(
        &mut flights,
        Way::FromClient,
        auth_input([0.0, 90.0], [0.5, 71.62, 0.5]),
    );
    feed(&mut flights, Way::FromClient, use_item(300));
    feed(
        &mut flights,
        Way::FromServer,
        add_actor(-6, 6, "minecraft:snowball", [0.5, 71.5, 0.5], [0.0; 3]),
    );
    assert!(!flights.take_notes().join("\n").contains("spawn"));

    feed(&mut flights, Way::FromClient, use_item(422));
    feed(
        &mut flights,
        Way::FromServer,
        add_actor(
            -7,
            7,
            "minecraft:ender_pearl",
            [0.5, 71.5, 0.5],
            [-1.5, 0.0, 0.0],
        ),
    );
    let step = MoveActorDelta {
        move_data: MoveActorDeltaData {
            actor_runtime_id: ActorRuntimeID(7),
            new_position_x: Some(F32LE(-1.0)),
            ..Default::default()
        },
    };
    feed(
        &mut flights,
        Way::FromServer,
        encoded(MoveActorDelta::ID, &step),
    );
    feed(
        &mut flights,
        Way::FromServer,
        encoded(
            RemoveActor::ID,
            &RemoveActor {
                target_actor_id: ActorUniqueID(-7),
            },
        ),
    );

    let notes = flights.take_notes().join("\n");
    assert!(
        notes.contains("spawn minecraft:ender_pearl mine=true at=0.5,71.5,0.5 velocity=-1.5,0,0"),
        "{notes}"
    );
    assert!(notes.contains("0,90,0.5,71.62,0.5"), "{notes}");
    assert!(notes.contains("delta at=-1,71.5,0.5"), "{notes}");
    for _ in 0..10 {
        feed(
            &mut flights,
            Way::FromClient,
            auth_input([0.0, 90.0], [0.5, 71.62, 0.5]),
        );
    }
    assert_eq!(flights.take_messages(), ["Pearl 1 saved: flew 1.5 blocks."]);
}

#[test]
fn fireballs_record_damage_knockback_and_broken_blocks() {
    use crate::flight::Flights;
    use bedrock_protocol::enums::ItemUseInventoryTransactionActionType;
    use bedrock_protocol::packets::{
        ItemRegistry, RemoveActor, SetActorMotion, StartGame, UpdateAttributes, UpdateBlock,
    };
    use bedrock_protocol::types::{
        ActorRuntimeID, ActorUniqueID, AttributeData, BlockPos, ItemData,
        ItemUseInventoryTransaction,
    };
    use bedrock_protocol::wire::{F32LE, I16LE, VarUInt, ZigZag32};

    let mut flights = Flights::default();
    let feed = |flights: &mut Flights, way, batch: Vec<u8>| {
        flights.batch(way, &split_batch(&batch).unwrap())
    };
    let item = |name: &str, id| {
        let mut item = ItemData::default();
        item.item_name = name.into();
        item.item_id = I16LE(id);
        item
    };
    let health = |value| {
        let mut attribute = AttributeData::default();
        attribute.name = "minecraft:health".into();
        attribute.current_value = F32LE(value);
        let mut update = UpdateAttributes::default();
        update.target_runtime_id = ActorRuntimeID(1);
        update.attribute_list = vec![attribute];
        encoded(UpdateAttributes::ID, &update)
    };
    let block = |id| {
        let mut update = UpdateBlock::default();
        update.block_position = BlockPos {
            x: ZigZag32(2),
            y: ZigZag32(70),
            z: ZigZag32(0),
        };
        update.block_runtime_id = VarUInt(id);
        encoded(UpdateBlock::ID, &update)
    };
    let mut game = StartGame::default();
    game.runtime_id = ActorRuntimeID(1);
    feed(&mut flights, Way::FromServer, encoded(StartGame::ID, &game));
    let items = vec![
        item("minecraft:fire_charge", 509),
        item("minecraft:red_wool", 35),
    ];
    feed(
        &mut flights,
        Way::FromServer,
        encoded(ItemRegistry::ID, &ItemRegistry { item_data: items }),
    );
    feed(&mut flights, Way::FromServer, health(20.0));

    // Placing wool teaches its block ID.
    let mut placed = ItemUseInventoryTransaction::default();
    placed.action_type = ItemUseInventoryTransactionActionType::Place;
    placed.item.id = I16LE(35);
    placed.item.block_runtime_id = VarUInt(777);
    feed(&mut flights, Way::FromClient, click_block(placed));
    feed(&mut flights, Way::FromServer, block(777));

    // Throwing at the ground clicks the block there, which is sent with the movement.
    let mut at_feet = ItemUseInventoryTransaction::default();
    at_feet.item.id = I16LE(509);

    let stand = || auth_input([90.0, 0.0], [0.5, 71.62, 0.5]);
    let blast = |flights: &mut Flights, unique| {
        feed(flights, Way::FromServer, block(0));
        let gone = RemoveActor {
            target_actor_id: ActorUniqueID(unique),
        };
        feed(flights, Way::FromServer, encoded(RemoveActor::ID, &gone));
        feed(flights, Way::FromServer, health(17.0));
        let mut push = SetActorMotion::default();
        push.target_runtime_id = ActorRuntimeID(1);
        push.motion = [0.0, 1.25, 0.0].into();
        feed(flights, Way::FromServer, encoded(SetActorMotion::ID, &push));
        for _ in 0..10 {
            feed(flights, Way::FromClient, stand());
        }
    };
    feed(&mut flights, Way::FromClient, click_block(at_feet));
    // Whatever entity the server uses, the one that appears after the throw is the fireball.
    feed(
        &mut flights,
        Way::FromServer,
        add_actor(-7, 7, "hive:projectile", [0.5, 71.0, 0.5], [0.0, -1.0, 0.0]),
    );
    blast(&mut flights, -7);
    let notes = flights.take_notes().join("\n");
    assert!(notes.contains("spawn hive:projectile mine=true"), "{notes}");
    assert!(
        notes.contains("at=2,70,0 was=777(minecraft:red_wool) now=0"),
        "{notes}"
    );
    assert!(
        notes.contains("flight 1 (me) t=2 motion=0,1.25,0"),
        "{notes}"
    );
    assert!(
        notes.contains("flight health t=2 actor=1 value=17"),
        "{notes}"
    );
    assert!(
        notes.contains("flight me t=12 look=90,0 at=0.5,71.62,0.5"),
        "{notes}"
    );
    assert_eq!(
        flights.take_messages(),
        [
            "Push 1 saved: 0.00 sideways, 1.25 up.",
            "Fireball 1 saved: flew 0.0 blocks, you lost 3.0 health, 1 blocks changed."
        ]
    );

    // Another player's fireball, ending beside the player.
    feed(&mut flights, Way::FromServer, health(20.0));
    feed(
        &mut flights,
        Way::FromServer,
        add_actor(-8, 8, "hive:projectile", [0.5, 71.62, 2.5], [0.0; 3]),
    );
    blast(&mut flights, -8);
    assert!(
        flights
            .take_notes()
            .join("\n")
            .contains("mine=false away=2")
    );
    let said = flights.take_messages();
    assert!(
        said[1]
            .starts_with("Fireball 2 saved: someone's, 2.0 blocks from you, you lost 3.0 health"),
        "{said:?}"
    );
}

#[test]
fn hive_items_effects_and_pushes_are_recorded() {
    use crate::flight::Flights;
    use bedrock_protocol::enums::{ItemUseInventoryTransactionActionType, MobEffectEvent};
    use bedrock_protocol::packets::{
        ItemRegistry, MobEffect, MovePlayer, SetActorMotion, StartGame,
    };
    use bedrock_protocol::types::{ActorRuntimeID, ItemData, ItemUseInventoryTransaction};
    use bedrock_protocol::wire::{F32LE, I16LE, ZigZag32};

    let mut flights = Flights::default();
    let feed = |flights: &mut Flights, way, batch: Vec<u8>| {
        flights.batch(way, &split_batch(&batch).unwrap())
    };
    let mut spring = ItemData::default();
    spring.item_name = "hivebed:spring".into();
    spring.item_id = I16LE(900);
    let mut game = StartGame::default();
    game.runtime_id = ActorRuntimeID(1);
    feed(&mut flights, Way::FromServer, encoded(StartGame::ID, &game));
    feed(
        &mut flights,
        Way::FromServer,
        encoded(
            ItemRegistry::ID,
            &ItemRegistry {
                item_data: vec![spring],
            },
        ),
    );

    let mut placed = ItemUseInventoryTransaction::default();
    placed.action_type = ItemUseInventoryTransactionActionType::Place;
    placed.item.id = I16LE(900);
    feed(&mut flights, Way::FromClient, click_block(placed));
    feed(
        &mut flights,
        Way::FromServer,
        add_actor(-9, 9, "hivebed:spring_entity", [1.5, 70.0, 0.5], [0.0; 3]),
    );

    let mut friend = MovePlayer::default();
    friend.player_runtime_id = ActorRuntimeID(5);
    friend.position = [3.5, 71.62, 0.5].into();
    friend.y_head_rotation = F32LE(90.0);
    feed(
        &mut flights,
        Way::FromServer,
        encoded(MovePlayer::ID, &friend),
    );
    let mut push = SetActorMotion::default();
    push.target_runtime_id = ActorRuntimeID(1);
    push.motion = [-2.4, 0.2, 0.0].into();
    feed(
        &mut flights,
        Way::FromServer,
        encoded(SetActorMotion::ID, &push),
    );

    let mut effect = MobEffect::default();
    effect.target_runtime_id = ActorRuntimeID(1);
    effect.event_id = MobEffectEvent::Add;
    effect.effect_id = ZigZag32(10);
    effect.effect_amplifier = ZigZag32(1);
    effect.effect_duration_ticks = ZigZag32(200);
    feed(
        &mut flights,
        Way::FromServer,
        encoded(MobEffect::ID, &effect),
    );

    // A packet that cannot be read is reported once instead of silently lost.
    let mut broken = Vec::new();
    push_packet(&mut broken, MobEffect::ID, &[]);
    feed(&mut flights, Way::FromServer, broken.clone());
    feed(&mut flights, Way::FromServer, broken);

    let notes = flights.take_notes().join("\n");
    assert!(
        notes.contains("flight item t=1 hivebed:spring Place"),
        "{notes}"
    );
    assert!(
        notes.contains("other-spawn t=1 hivebed:spring_entity"),
        "{notes}"
    );
    assert!(
        notes.contains("flight 1 (me) t=1 motion=-2.4,0.2,0 inputs 1:"),
        "{notes}"
    );
    assert!(notes.contains("others 5:0,90,3.5,71.62,0.5"), "{notes}");
    assert!(
        notes.contains("effect t=1 Add id=10 amplifier=1 ticks=200"),
        "{notes}"
    );
    assert_eq!(
        notes.matches("unreadable packet id=28").count(),
        1,
        "{notes}"
    );
    assert_eq!(
        flights.take_messages(),
        [
            "Push 1 saved: 2.40 sideways, 0.20 up.",
            "Effect 10 saved: level 2 for 10.0 seconds."
        ]
    );
}

#[test]
fn long_lines_are_split_and_marked() {
    let mut log = Log::default();
    log.note("x".repeat(2000));
    let lines = log.drain();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with(TAG) && lines[1].starts_with(MORE) && lines[2].starts_with(MORE));
    assert!(lines.iter().all(|line| line.len() < 1024));
}
