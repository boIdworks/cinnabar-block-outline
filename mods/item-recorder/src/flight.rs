//! Records how pearls, fireballs, wind charges and a server's own items behave, so they can be
//! copied exactly.
//!
//! When the player throws one, the entity that then appears beside them is written to
//! `client.log` tick by tick, with the aim and movement that threw it and what followed: where it
//! teleported them, how it pushed and hurt them, the blocks it broke, its sounds and its
//! cooldown. Other players' throws are written too, so being hit by one is recorded from the
//! victim's side. Every push, effect, health change and use of an item that is not vanilla is written
//! as well. Nothing is changed or
//! sent to the server.

use std::collections::{HashMap, VecDeque};

use bedrock_protocol::enums::{InputData, ItemUseInventoryTransactionActionType, MobEffectEvent};
use bedrock_protocol::packets::{
    ActorEvent, AddActor, AddPlayer, CompletedUsingItem, InventoryContent, InventorySlot,
    InventoryTransaction, ItemRegistry, LevelEvent, LevelEventGeneric, LevelSoundEvent,
    MobArmorEquipment, MobEffect, MoveActorAbsolute, MoveActorDelta, MovePlayer, PlaySound,
    PlayerAuthInput, PlayerStartItemCooldown, RemoveActor, SetActorMotion, SpawnParticleEffect,
    StartGame, UpdateAttributes, UpdateBlock, UpdateSubChunkBlocks,
};
use bedrock_protocol::types::{
    BlockPos, InventoryTransactionPacketData, ItemUseInventoryTransaction,
    NetworkItemStackDescriptorSerializedData,
};
use bedrock_protocol::wire::{self, Decode};

use crate::log::Way;
use crate::log::hex;
use crate::wire::Packet;

/// A thrown item that is recorded.
struct Kind {
    item: &'static str,
    /// Part of the name of its entity, to recognise other players' throws.
    entity: &'static str,
    label: &'static str,
    /// Throws confirmed in chat in a session; later ones are only logged.
    confirmed: u32,
}

const KINDS: [Kind; 3] = [
    Kind {
        item: "minecraft:ender_pearl",
        entity: "pearl",
        label: "Pearl",
        confirmed: 12,
    },
    Kind {
        item: "minecraft:fire_charge",
        entity: "fireball",
        label: "Fireball",
        confirmed: 60,
    },
    Kind {
        item: "minecraft:wind_charge",
        entity: "wind_charge",
        label: "Wind charge",
        confirmed: 0,
    },
];
/// Player inputs (one a tick) kept to show the aim and movement behind a throw.
const INPUTS_KEPT: usize = 30;
/// Ticks after using a pearl in which a new entity beside the player is that pearl.
const THROW_WINDOW: u32 = 40;
/// Blocks from the player's eyes within which a throw appears.
const THROW_REACH: f32 = 6.0;
const MAX_TRACKED: usize = 8;
/// Ticks after which a flight still without an end is given up on.
const MAX_FLIGHT: u32 = 400;
/// Ticks after a flight ends in which what it did is still logged: long enough for the player to
/// land again after being thrown into the air.
const AFTERMATH: u32 = 60;
/// Ticks after a flight ends at which it is confirmed in chat, once its damage has arrived.
const SETTLED: u32 = 10;
/// Blocks from a flight within which sounds, particles and broken blocks belong to it.
const BLAST_REACH: f32 = 12.0;
/// Blocks from the player within which another player's throw is confirmed in chat.
const HIT_REACH: f32 = 8.0;
/// Changed blocks remembered, to tell what a blast broke.
const BLOCKS_KEPT: usize = 8192;
/// The container that holds the player's armour.
const ARMOR: u32 = 120;
/// The namespace of the game's own items.
const VANILLA: &str = "minecraft:";
/// Blocks from the player within which other players are written down with a push.
const PLAYERS_REACH: f32 = 16.0;
/// Pushes and effects confirmed in chat in a session.
const CONFIRMED: u32 = 200;
/// Bytes of a packet or of an item's data written as hex.
const HEX: usize = 96;

type Point = [f32; 3];
type Cell = [i32; 3];

struct Input {
    tick: u32,
    pitch: f32,
    yaw: f32,
    at: Point,
    delta: Point,
}

/// Another player, as last seen.
struct Other {
    at: Point,
    /// Pitch and yaw in degrees.
    look: [f32; 2],
}

struct Flight {
    runtime: u64,
    unique: i64,
    entity: String,
    /// Index into [`KINDS`].
    kind: usize,
    mine: bool,
    from: Point,
    at: Point,
    began: u32,
    moves: u32,
}

/// A flight that has ended and is not confirmed in chat yet.
struct Landing {
    kind: usize,
    mine: bool,
    from: Point,
    at: Point,
    /// Blocks between the end of the flight and the player's eyes.
    away: f32,
    ended: u32,
    health: Option<f32>,
}

#[derive(Default)]
pub struct Flights {
    /// Ticks counted by the player's own inputs.
    tick: u32,
    inputs: VecDeque<Input>,
    /// The player's own runtime ID.
    me: Option<u64>,
    /// The server's item names by ID.
    items: HashMap<i16, String>,
    /// Entity names learned from the player's own throws, to recognise the same from others.
    learned: HashMap<String, usize>,
    others: HashMap<u64, Other>,
    /// Everything around the player is written down until this tick.
    open_until: Option<u32>,
    pushes: u32,
    effects: u32,
    /// Packets that could not be read, written down once each.
    unreadable: Vec<u32>,
    /// When an item (index into [`KINDS`]) was used whose entity has not appeared yet.
    used: Option<(usize, u32)>,
    ended: Option<u32>,
    tracked: Vec<Flight>,
    landings: Vec<Landing>,
    /// Flights confirmed in chat, by kind.
    saved: [u32; KINDS.len()],
    health: Option<f32>,
    armor: [i16; 4],
    /// Blocks changed since joining, by position.
    blocks: HashMap<Cell, u32>,
    /// Names of the blocks the player placed, by block runtime ID.
    block_names: HashMap<u32, String>,
    /// Blocks changed near a flight, with the tick.
    changed: VecDeque<(u32, Cell)>,
    notes: Vec<String>,
    messages: Vec<String>,
}

/// Whether an item is the server's own; empty names are unknown items.
fn custom(name: &str) -> bool {
    name.contains(':') && !name.starts_with(VANILLA)
}

/// Degrees from a rotation sent as a byte.
fn degrees(byte: u8) -> f32 {
    f32::from(byte as i8) * 360.0 / 256.0
}

fn point([x, y, z]: Point) -> String {
    format!("{x},{y},{z}")
}

fn distance(a: Point, b: Point) -> f32 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>()
        .sqrt()
}

fn cell(at: &BlockPos) -> Cell {
    [at.x.0, at.y.0, at.z.0]
}

fn middle(cell: Cell) -> Point {
    cell.map(|axis| axis as f32 + 0.5)
}

impl Flights {
    pub fn batch(&mut self, way: Way, packets: &[Packet<'_>]) {
        for packet in packets {
            match way {
                Way::FromClient => self.client_packet(packet),
                Way::FromServer => self.server_packet(packet),
            }
        }
    }

    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// Chat lines to show the player.
    pub fn take_messages(&mut self) -> Vec<String> {
        std::mem::take(&mut self.messages)
    }

    fn read<T: Decode>(&mut self, packet: &Packet<'_>) -> Option<T> {
        let body = packet.body().rest();
        let read = T::decode(&mut wire::Reader::new(body)).ok();
        if read.is_none() && !self.unreadable.contains(&packet.id) {
            self.unreadable.push(packet.id);
            self.notes.push(format!(
                "flight unreadable packet id={} hex={}",
                packet.id,
                hex(body, HEX)
            ));
        }
        read
    }

    /// Writes everything around the player down for a while.
    fn open(&mut self) {
        self.open_until = Some(self.tick.wrapping_add(AFTERMATH));
    }

    fn client_packet(&mut self, packet: &Packet<'_>) {
        match packet.id {
            PlayerAuthInput::ID => {
                self.tick = self.tick.wrapping_add(1);
                if let Some(input) = self.read::<PlayerAuthInput>(packet) {
                    if self.inputs.len() == INPUTS_KEPT {
                        self.inputs.pop_front();
                    }
                    self.inputs.push_back(Input {
                        tick: self.tick,
                        pitch: input.player_rotation.x,
                        yaw: input.player_rotation.y,
                        at: input.position.to_array(),
                        delta: input.pos_delta.to_array(),
                    });
                    if self.recent() {
                        let held = |flag| input.input_data.contains(&flag) as u8;
                        self.notes.push(format!(
                            "flight me t={} look={},{} at={} delta={} move={},{} sprint={} jump={} ground={}",
                            self.tick,
                            input.player_rotation.x,
                            input.player_rotation.y,
                            point(input.position.to_array()),
                            point(input.pos_delta.to_array()),
                            input.move_vector.x,
                            input.move_vector.y,
                            held(InputData::Sprinting),
                            held(InputData::StartJumping),
                            held(InputData::VerticalCollision),
                        ));
                    }
                    if let Some(packed) = &input.item_use_transaction {
                        // Items clicked on a block travel with the movement.
                        self.item_used(&packed.item_use_transaction);
                    }
                }
                let now = self.tick;
                self.tracked
                    .retain(|flight| now.wrapping_sub(flight.began) < MAX_FLIGHT);
                self.settle();
            }
            InventoryTransaction::ID => {
                let Some(InventoryTransaction { transaction, .. }) = self.read(packet) else {
                    return;
                };
                match transaction {
                    InventoryTransactionPacketData::ItemUseInventoryTransaction(used) => {
                        self.item_used(&used)
                    }
                    InventoryTransactionPacketData::ItemUseOnActorInventoryTransaction {
                        runtime_id,
                        action_type,
                        item,
                        ..
                    } => {
                        let name = self.item_name(item.id.0);
                        if custom(&name) {
                            self.open();
                            let line = format!(
                                "flight hit t={} {name} {action_type:?} actor={} {}",
                                self.tick,
                                runtime_id.0,
                                self.surroundings()
                            );
                            self.notes.push(line);
                        }
                    }
                    InventoryTransactionPacketData::ItemReleaseInventoryTransaction { .. }
                        if self.recent() =>
                    {
                        self.notes.push(format!("flight released t={}", self.tick));
                    }
                    _ => {}
                }
            }
            MobArmorEquipment::ID => self.armor_worn(packet),
            _ => {}
        }
    }

    fn server_packet(&mut self, packet: &Packet<'_>) {
        let tick = self.tick;
        match packet.id {
            ItemRegistry::ID => {
                let Some(items) = self.read::<ItemRegistry>(packet) else {
                    return;
                };
                self.items = items
                    .item_data
                    .iter()
                    .map(|i| (i.item_id.0, i.item_name.to_string_lossy().to_string()))
                    .collect();
                let ids: Vec<_> = KINDS
                    .iter()
                    .map(|kind| {
                        let id = self
                            .items
                            .iter()
                            .find(|(_, name)| *name == kind.item)
                            .map(|(id, _)| *id);
                        format!("{}={id:?}", kind.item)
                    })
                    .collect();
                self.notes.push(format!("flight items {}", ids.join(" ")));
            }
            StartGame::ID => {
                self.me = self.read::<StartGame>(packet).map(|game| game.runtime_id.0);
                self.notes.push(format!("flight me id={:?}", self.me));
            }
            AddActor::ID => {
                if let Some(actor) = self.read::<AddActor>(packet) {
                    self.spawned(&actor);
                }
            }
            AddPlayer::ID => {
                let Some(player) = self.read::<AddPlayer>(packet) else {
                    return;
                };
                let look = [player.rotation.x, player.rotation.y];
                self.others.insert(
                    player.target_runtime_id.0,
                    Other {
                        at: player.position.to_array(),
                        look,
                    },
                );
            }
            MoveActorDelta::ID => {
                let Some(MoveActorDelta { move_data: data }) = self.read(packet) else {
                    return;
                };
                if let Some(other) = self.others.get_mut(&data.actor_runtime_id.0) {
                    other.at[0] = data.new_position_x.map_or(other.at[0], |x| x.0);
                    other.at[1] = data.new_position_y.map_or(other.at[1], |y| y.0);
                    other.at[2] = data.new_position_z.map_or(other.at[2], |z| z.0);
                    other.look[0] = data
                        .rotation_x
                        .map_or(other.look[0], |x| degrees(x.0 as u8));
                    other.look[1] = data
                        .rotation_y_head
                        .map_or(other.look[1], |y| degrees(y.0 as u8));
                }
                let Some(flight) = self.flight(data.actor_runtime_id.0) else {
                    return;
                };
                // An axis that did not change is left out.
                flight.at[0] = data.new_position_x.map_or(flight.at[0], |x| x.0);
                flight.at[1] = data.new_position_y.map_or(flight.at[1], |y| y.0);
                flight.at[2] = data.new_position_z.map_or(flight.at[2], |z| z.0);
                self.moved(data.actor_runtime_id.0, "delta");
            }
            MoveActorAbsolute::ID => {
                let Some(MoveActorAbsolute { move_data: data }) = self.read(packet) else {
                    return;
                };
                if let Some(other) = self.others.get_mut(&data.actor_runtime_id.0) {
                    other.at = data.position.to_array();
                    other.look = [degrees(data.rotation_x.0), degrees(data.rotation_y_head.0)];
                }
                let Some(flight) = self.flight(data.actor_runtime_id.0) else {
                    return;
                };
                flight.at = data.position.to_array();
                self.moved(data.actor_runtime_id.0, "absolute");
            }
            SetActorMotion::ID => {
                let Some(motion) = self.read::<SetActorMotion>(packet) else {
                    return;
                };
                let id = motion.target_runtime_id.0;
                let speed = motion.motion.to_array();
                if self.me == Some(id) {
                    self.pushed(id, speed);
                } else if self.recent() {
                    self.notes
                        .push(format!("flight {id} t={tick} motion={}", point(speed)));
                }
            }
            MobEffect::ID => {
                let Some(effect) = self.read::<MobEffect>(packet) else {
                    return;
                };
                if self.me != Some(effect.target_runtime_id.0) {
                    return;
                }
                self.open();
                self.notes.push(format!(
                    "flight effect t={tick} {:?} id={} amplifier={} ticks={} particles={}",
                    effect.event_id,
                    effect.effect_id.0,
                    effect.effect_amplifier.0,
                    effect.effect_duration_ticks.0,
                    effect.show_particles
                ));
                self.effects += 1;
                if effect.event_id == MobEffectEvent::Add && self.effects <= CONFIRMED {
                    self.messages.push(format!(
                        "Effect {} saved: level {} for {:.1} seconds.",
                        effect.effect_id.0,
                        effect.effect_amplifier.0 + 1,
                        effect.effect_duration_ticks.0 as f32 / 20.0
                    ));
                }
            }
            CompletedUsingItem::ID => {
                let Some(done) = self.read::<CompletedUsingItem>(packet) else {
                    return;
                };
                let name = self.item_name(done.item_id.0);
                self.notes.push(format!(
                    "flight finished t={tick} {name} method={}",
                    done.item_use_method.0
                ));
            }
            ActorEvent::ID if self.recent() => {
                let Some(event) = self.read::<ActorEvent>(packet) else {
                    return;
                };
                self.notes.push(format!(
                    "flight event t={tick} actor={} {:?} data={}",
                    event.target_runtime_id.0, event.event_id, event.data.0
                ));
            }
            UpdateBlock::ID => {
                let Some(update) = self.read::<UpdateBlock>(packet) else {
                    return;
                };
                if update.layer.0 == 0 {
                    self.block_changed(cell(&update.block_position), update.block_runtime_id.0);
                }
            }
            UpdateSubChunkBlocks::ID => {
                let Some(update) = self.read::<UpdateSubChunkBlocks>(packet) else {
                    return;
                };
                for block in &update.blocks_changed.blocks_changed_standards {
                    self.block_changed(cell(&block.pos), block.runtime_id.0);
                }
            }
            LevelSoundEvent::ID if self.recent() => {
                let Some(sound) = self.read::<LevelSoundEvent>(packet) else {
                    return;
                };
                let at = sound.position.to_array();
                if self.near(at) {
                    let name = sound.sound_event.to_string_lossy();
                    self.notes.push(format!(
                        "flight sound t={tick} {name:?} at={} data={}",
                        point(at),
                        sound.data.0
                    ));
                }
            }
            PlaySound::ID if self.recent() => {
                let Some(sound) = self.read::<PlaySound>(packet) else {
                    return;
                };
                // This packet counts in eighths of a block.
                let at = cell(&sound.position).map(|axis| axis as f32 / 8.0);
                if self.near(at) {
                    self.notes.push(format!(
                        "flight play-sound t={tick} {:?} at={} volume={} pitch={}",
                        sound.name.to_string_lossy(),
                        point(at),
                        sound.volume.0,
                        sound.pitch.0
                    ));
                }
            }
            SpawnParticleEffect::ID if self.recent() => {
                let Some(effect) = self.read::<SpawnParticleEffect>(packet) else {
                    return;
                };
                let at = effect.position.to_array();
                if self.near(at) {
                    let name = effect.effect_name.to_string_lossy();
                    self.notes.push(format!(
                        "flight particle t={tick} {name:?} at={}",
                        point(at)
                    ));
                }
            }
            LevelEvent::ID if self.recent() => {
                let Some(event) = self.read::<LevelEvent>(packet) else {
                    return;
                };
                let at = event.position.to_array();
                if self.near(at) {
                    self.notes.push(format!(
                        "flight level-event t={tick} id={} at={} data={}",
                        event.event_id.0,
                        point(at),
                        event.data.0
                    ));
                }
            }
            LevelEventGeneric::ID if self.recent() => {
                let Some(event) = self.read::<LevelEventGeneric>(packet) else {
                    return;
                };
                self.notes.push(format!(
                    "flight level-event-generic t={tick} id={}",
                    event.event_id.0
                ));
            }
            MobArmorEquipment::ID => self.armor_worn(packet),
            InventoryContent::ID => {
                let Some(content) = self.read::<InventoryContent>(packet) else {
                    return;
                };
                for (slot, item) in content.slots.iter().enumerate() {
                    if content.container_id.0 == ARMOR {
                        self.wear(slot, item.id.0);
                    } else if content.container_id.0 == 0 {
                        self.holds(slot, item);
                    }
                }
            }
            InventorySlot::ID => {
                let Some(changed) = self.read::<InventorySlot>(packet) else {
                    return;
                };
                if u32::from(changed.container_id.0) == ARMOR {
                    self.wear(changed.slot.0 as usize, changed.item.id.0);
                } else if changed.container_id.0 == 0 {
                    self.holds(changed.slot.0 as usize, &changed.item);
                }
            }
            RemoveActor::ID if !self.tracked.is_empty() => {
                let Some(removed) = self.read::<RemoveActor>(packet) else {
                    return;
                };
                let Some(at) = self
                    .tracked
                    .iter()
                    .position(|f| f.unique == removed.target_actor_id.0)
                else {
                    return;
                };
                let flight = self.tracked.remove(at);
                self.landed(&flight);
            }
            MovePlayer::ID => {
                let Some(moved) = self.read::<MovePlayer>(packet) else {
                    return;
                };
                let id = moved.player_runtime_id.0;
                if self.me != Some(id) {
                    let look = [moved.rotation.x, moved.y_head_rotation.0];
                    self.others.insert(
                        id,
                        Other {
                            at: moved.position.to_array(),
                            look,
                        },
                    );
                }
                if moved.teleport_data.is_some() && (self.recent() || self.used.is_some()) {
                    self.notes.push(format!(
                        "flight teleport t={tick} player={} to={} rotation={},{}",
                        moved.player_runtime_id.0,
                        point(moved.position.to_array()),
                        moved.rotation.x,
                        moved.rotation.y
                    ));
                }
            }
            UpdateAttributes::ID => {
                let Some(update) = self.read::<UpdateAttributes>(packet) else {
                    return;
                };
                let actor = update.target_runtime_id.0;
                for attribute in &update.attribute_list {
                    let name = attribute.name.to_string_lossy();
                    let value = attribute.current_value.0;
                    let name = match &*name {
                        "minecraft:health" => "health",
                        "minecraft:absorption" => "absorption",
                        "minecraft:knockback_resistance" => "knockback-resistance",
                        _ => continue,
                    };
                    if name == "health" && self.me == Some(actor) {
                        self.health = Some(value);
                    }
                    if self.recent() || self.me == Some(actor) {
                        self.notes.push(format!(
                            "flight {name} t={tick} actor={actor} value={value}"
                        ));
                    }
                }
            }
            PlayerStartItemCooldown::ID => {
                if let Some(cooldown) = self.read::<PlayerStartItemCooldown>(packet) {
                    self.notes.push(format!(
                        "flight cooldown t={tick} category={:?} ticks={}",
                        cooldown.item_category.to_string_lossy(),
                        cooldown.duration_ticks.0
                    ));
                }
            }
            _ => {}
        }
    }

    fn flight(&mut self, runtime: u64) -> Option<&mut Flight> {
        self.tracked
            .iter_mut()
            .find(|flight| flight.runtime == runtime)
    }

    /// Whether a flight is in the air or has only just ended.
    fn recent(&self) -> bool {
        // Ticks wrap, so "not past yet" is a difference in the lower half.
        self.open_until
            .is_some_and(|until| until.wrapping_sub(self.tick) <= AFTERMATH)
            || !self.tracked.is_empty()
            || self
                .ended
                .is_some_and(|end| self.tick.wrapping_sub(end) <= AFTERMATH)
    }

    /// Whether something happened close enough to a flight, or to the player, to belong to it.
    fn near(&self, at: Point) -> bool {
        self.tracked
            .iter()
            .any(|flight| distance(flight.at, at) <= BLAST_REACH)
            || self
                .landings
                .iter()
                .any(|landing| distance(landing.at, at) <= BLAST_REACH)
            || self
                .inputs
                .back()
                .is_some_and(|input| distance(input.at, at) <= BLAST_REACH)
    }

    fn item_name(&self, id: i16) -> String {
        self.items
            .get(&id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    /// The player's last movements and the other players nearby, to explain a push.
    fn surroundings(&self) -> String {
        let inputs = self.inputs.iter().rev().take(8).rev().map(|input| {
            format!(
                "{}:{},{},{},{}",
                input.tick,
                input.pitch,
                input.yaw,
                point(input.at),
                point(input.delta)
            )
        });
        let me = self.inputs.back().map(|input| input.at);
        let mut others: Vec<_> = self
            .others
            .iter()
            .filter(|(_, other)| me.is_some_and(|me| distance(me, other.at) <= PLAYERS_REACH))
            .map(|(id, other)| {
                format!(
                    "{id}:{},{},{}",
                    other.look[0],
                    other.look[1],
                    point(other.at)
                )
            })
            .collect();
        others.sort();
        format!(
            "inputs {} others {}",
            inputs.collect::<Vec<_>>().join(" "),
            others.join(" ")
        )
    }

    fn pushed(&mut self, id: u64, speed: Point) {
        if speed == [0.0; 3] {
            self.notes
                .push(format!("flight {id} (me) t={} motion=0,0,0", self.tick));
            return;
        }
        self.open();
        let line = format!(
            "flight {id} (me) t={} motion={} {}",
            self.tick,
            point(speed),
            self.surroundings()
        );
        self.notes.push(line);
        self.pushes += 1;
        if self.pushes <= CONFIRMED {
            let side = speed[0].hypot(speed[2]);
            self.messages.push(format!(
                "Push {} saved: {side:.2} sideways, {:.2} up.",
                self.pushes, speed[1]
            ));
        }
    }

    /// Writes down one of the server's own items in the inventory, whose data holds its durability.
    fn holds(&mut self, slot: usize, item: &NetworkItemStackDescriptorSerializedData) {
        let name = self.item_name(item.id.0);
        if custom(&name) {
            self.notes.push(format!(
                "flight holds t={} slot={slot} {name} count={} aux={} data={}",
                self.tick,
                item.stack_size.0,
                item.aux_value.0,
                hex(&item.user_data_buffer, HEX)
            ));
        }
    }

    fn item_used(&mut self, used: &ItemUseInventoryTransaction) {
        let id = used.item.id.0;
        let name = self.items.get(&id).map_or("", String::as_str);
        if let Some(kind) = KINDS.iter().position(|kind| kind.item == name) {
            self.used = Some((kind, self.tick));
            self.notes.push(format!(
                "flight used t={} {name} {:?} from={} left={} armor={}",
                self.tick,
                used.action_type,
                point(used.from_position.to_array()),
                used.item.stack_size.0,
                self.armor_names()
            ));
            return;
        }
        let name = name.to_owned();
        if custom(&name) && used.action_type != ItemUseInventoryTransactionActionType::Destroy {
            self.open();
            let line = format!(
                "flight item t={} {name} {:?} block={:?} face={} click={} left={} {}",
                self.tick,
                used.action_type,
                cell(&used.position),
                used.face.0,
                point(used.click_position.to_array()),
                used.item.stack_size.0,
                self.surroundings()
            );
            self.notes.push(line);
        }
        if used.action_type == ItemUseInventoryTransactionActionType::Place
            && used.item.block_runtime_id.0 != 0
        {
            self.block_names.insert(used.item.block_runtime_id.0, name);
        }
    }

    fn block_changed(&mut self, at: Cell, now: u32) {
        let was = self.blocks.get(&at).copied();
        if self.recent() && self.near(middle(at)) {
            let name = |id: u32| match self.block_names.get(&id) {
                Some(name) => format!("{id}({name})"),
                None => id.to_string(),
            };
            let [x, y, z] = at;
            let was = was.map_or("?".into(), name);
            self.notes.push(format!(
                "flight block t={} at={x},{y},{z} was={was} now={}",
                self.tick,
                name(now)
            ));
            self.changed.push_back((self.tick, at));
        }
        if self.blocks.len() >= BLOCKS_KEPT {
            self.blocks.clear();
        }
        self.blocks.insert(at, now);
    }

    fn armor_worn(&mut self, packet: &Packet<'_>) {
        let Some(worn) = self.read::<MobArmorEquipment>(packet) else {
            return;
        };
        if self.me != Some(worn.target_runtime_id.0) {
            return;
        }
        for (slot, item) in [&worn.head, &worn.torso, &worn.legs, &worn.feet]
            .into_iter()
            .enumerate()
        {
            self.wear(slot, item.id.0);
        }
    }

    fn wear(&mut self, slot: usize, item: i16) {
        let Some(worn) = self.armor.get_mut(slot) else {
            return;
        };
        if *worn != item {
            *worn = item;
            self.notes.push(format!(
                "flight armor t={} {}",
                self.tick,
                self.armor_names()
            ));
        }
    }

    fn armor_names(&self) -> String {
        let name = |id: &i16| match self.items.get(id) {
            _ if *id == 0 => "-".to_owned(),
            Some(name) => name.trim_start_matches("minecraft:").to_owned(),
            None => id.to_string(),
        };
        self.armor.iter().map(name).collect::<Vec<_>>().join(",")
    }

    fn spawned(&mut self, actor: &AddActor) {
        let entity = actor.actor_type.to_string_lossy().to_string();
        let beside = self
            .inputs
            .back()
            .is_some_and(|input| distance(input.at, actor.position.to_array()) <= THROW_REACH);
        let thrown = self
            .used
            .filter(|(_, used)| self.tick.wrapping_sub(*used) <= THROW_WINDOW)
            .map(|(kind, _)| kind);
        let known = KINDS
            .iter()
            .position(|kind| entity.contains(kind.entity))
            .or_else(|| self.learned.get(&entity).copied());
        // A known throw of another kind beside the player is someone else's.
        let mine = beside && thrown.is_some() && (known.is_none() || known == thrown);
        let Some(kind) = (if mine { thrown } else { known }) else {
            // Not a throw, but it may be what an item leaves behind, such as a placed spring.
            if self.recent() && self.near(actor.position.to_array()) {
                self.notes.push(format!(
                    "flight other-spawn t={} {entity} id={} at={}",
                    self.tick,
                    actor.target_runtime_id.0,
                    point(actor.position.to_array())
                ));
            }
            return;
        };
        if mine {
            self.learned.insert(entity.clone(), kind);
        }
        if self.tracked.len() == MAX_TRACKED {
            return;
        }
        let id = actor.target_runtime_id.0;
        self.notes.push(format!(
            "flight {id} t={} spawn {entity} mine={mine} at={} velocity={} rotation={},{}",
            self.tick,
            point(actor.position.to_array()),
            point(actor.velocity.to_array()),
            actor.rotation.x,
            actor.rotation.y
        ));
        if mine {
            let inputs: Vec<_> = self
                .inputs
                .iter()
                .map(|input| {
                    format!(
                        "{}:{},{},{}",
                        input.tick,
                        input.pitch,
                        input.yaw,
                        point(input.at)
                    )
                })
                .collect();
            self.notes.push(format!(
                "flight {id} used={:?} inputs {}",
                self.used,
                inputs.join(" ")
            ));
            self.used = None;
        }
        self.tracked.push(Flight {
            runtime: id,
            unique: actor.target_actor_id.0,
            entity,
            kind,
            mine,
            from: actor.position.to_array(),
            at: actor.position.to_array(),
            began: self.tick,
            moves: 0,
        });
    }

    fn moved(&mut self, runtime: u64, how: &str) {
        let tick = self.tick;
        let Some(flight) = self.flight(runtime) else {
            return;
        };
        flight.moves += 1;
        let line = format!("flight {runtime} t={tick} {how} at={}", point(flight.at));
        self.notes.push(line);
    }

    fn landed(&mut self, flight: &Flight) {
        self.ended = Some(self.tick);
        let ticks = self.tick.wrapping_sub(flight.began);
        let away = self
            .inputs
            .back()
            .map_or(f32::MAX, |input| distance(input.at, flight.at));
        self.notes.push(format!(
            "flight {} t={} end {} ticks={ticks} moves={} mine={} away={away} armor={}",
            flight.runtime,
            self.tick,
            flight.entity,
            flight.moves,
            flight.mine,
            self.armor_names()
        ));
        if flight.mine || away <= HIT_REACH {
            self.landings.push(Landing {
                kind: flight.kind,
                mine: flight.mine,
                from: flight.from,
                at: flight.at,
                away,
                ended: self.tick,
                health: self.health,
            });
        }
    }

    /// Confirms in chat the flights whose effects have arrived.
    fn settle(&mut self) {
        let now = self.tick;
        while self
            .changed
            .front()
            .is_some_and(|(tick, _)| now.wrapping_sub(*tick) > 2 * SETTLED)
        {
            self.changed.pop_front();
        }
        while self
            .landings
            .first()
            .is_some_and(|landing| now.wrapping_sub(landing.ended) >= SETTLED)
        {
            let landing = self.landings.remove(0);
            let kind = &KINDS[landing.kind];
            let saved = &mut self.saved[landing.kind];
            *saved += 1;
            if *saved > kind.confirmed {
                continue;
            }
            let mut message = if landing.mine {
                format!(
                    "{} {saved} saved: flew {:.1} blocks",
                    kind.label,
                    distance(landing.from, landing.at)
                )
            } else {
                format!(
                    "{} {saved} saved: someone's, {:.1} blocks from you",
                    kind.label, landing.away
                )
            };
            if let (Some(before), Some(after)) = (landing.health, self.health)
                && after < before
            {
                message += &format!(", you lost {:.1} health", before - after);
            }
            let broken = self
                .changed
                .iter()
                .filter(|(tick, at)| {
                    tick.wrapping_add(2) >= landing.ended
                        && distance(middle(*at), landing.at) <= HIT_REACH
                })
                .count();
            if broken > 0 {
                message += &format!(", {broken} blocks changed");
            }
            self.messages.push(message + ".");
        }
    }
}
