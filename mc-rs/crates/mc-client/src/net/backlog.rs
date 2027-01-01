//! What the packets between the connection task and the game loop hold in memory while they wait.
//!
//! The task decodes packets as they arrive and the game loop applies them once a frame, so some
//! wait between the two. java: `Minecraft.scheduledTasks` and 1.7.10's `receivedPacketsQueue`,
//! which have no limit.
//!
//! So a [`Backlog`] counts what waits. At its limit the task stops reading the socket until the
//! game has caught up: nothing is dropped and no connection is closed over it, the rest waits on
//! the server's side.

// A list and a text count for the room they take, which only the `Vec` and the `String` know.
#![allow(clippy::ptr_arg)]

use std::sync::atomic::{AtomicUsize, Ordering};

use mc_protocol::item::ItemStack;
use mc_protocol::metadata::{MetadataEntry, MetadataValue};
use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::v5::metadata::{MetadataEntry5, MetadataValue5};
use mc_protocol::v5::S2CPlay5;
use tokio::sync::Notify;

use super::ToGame;

/// How much the packets waiting for the game may hold before the task stops reading: 512 MiB.
/// Chunk columns dominate, at up to about 400 KB each (the packet and its unpacked column): this
/// is more than 1,300 full-height ones, three times the view of a vanilla server's largest view
/// distance, 10 (441 columns), waiting in a single frame.
pub(crate) const MAX_BYTES: usize = 512 << 20;

/// What every message counts for, besides what hangs off it: the message itself in its queue and
/// the packet's small allocations.
pub(crate) const MESSAGE_BYTES: usize = 256;

/// What an allocation takes besides its contents.
const ALLOCATION_BYTES: usize = 16;

/// The messages between one connection task and the game loop: how many, and what they hold.
#[derive(Debug)]
pub(crate) struct Backlog {
    bytes: AtomicUsize,
    messages: AtomicUsize,
    limit: usize,
    room: Notify,
}

impl Default for Backlog {
    fn default() -> Self {
        Self::with_limit(MAX_BYTES)
    }
}

impl Backlog {
    /// An empty backlog that is full at `limit` bytes.
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            bytes: AtomicUsize::new(0),
            messages: AtomicUsize::new(0),
            limit,
            room: Notify::new(),
        }
    }

    /// Count `message`; call it before the message is queued.
    pub(crate) fn add(&self, message: &ToGame) {
        self.messages.fetch_add(1, Ordering::Relaxed);
        self.bytes
            .fetch_add(message_bytes(message), Ordering::Relaxed);
    }

    /// The game took `message`. One that was never counted (the connection's lifecycle messages)
    /// changes nothing below zero.
    pub(crate) fn remove(&self, message: &ToGame) {
        let less = |counter: &AtomicUsize, by: usize| {
            let step = |held: usize| Some(held.saturating_sub(by));
            match counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, step) {
                Ok(before) | Err(before) => before,
            }
        };
        less(&self.messages, 1);
        if less(&self.bytes, message_bytes(message)) >= self.limit {
            self.room.notify_one();
        }
    }

    /// How many messages wait.
    pub(crate) fn messages(&self) -> usize {
        self.messages.load(Ordering::Relaxed)
    }

    /// What the waiting messages hold.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    /// Whether the task should stop reading.
    pub(crate) fn is_full(&self) -> bool {
        self.bytes.load(Ordering::Relaxed) >= self.limit
    }

    /// Completes once the backlog is not full. For the connection task alone: a wake-up is kept
    /// for one waiter.
    pub(crate) async fn room(&self) {
        while self.is_full() {
            self.room.notified().await;
        }
    }
}

/// About how much memory `message` holds while it waits. Everything that can be large is counted:
/// the lists and texts as they are decoded, and NBT by its values.
#[must_use]
pub(crate) fn message_bytes(message: &ToGame) -> usize {
    MESSAGE_BYTES
        + match message {
            ToGame::Packet(packet) => packet_bytes(packet),
            ToGame::RawPacket(tapped) => packet_bytes(&tapped.0) + tapped.1.len(),
            // The packet and the columns unpacked from it.
            ToGame::ChunkPacket(job) => 2 * job.data_bytes(),
            ToGame::RawChunkPacket(job, raw) => 2 * job.data_bytes() + raw.len(),
            ToGame::PacketV5(packet) => packet_v5_bytes(packet),
            ToGame::RawPacketV5(tapped) => packet_v5_bytes(&tapped.0) + tapped.1.len(),
            ToGame::ChunkPacketV5(job, _) => 2 * job.data_bytes(),
            ToGame::RawChunkPacketV5(job, _, raw) => 2 * job.data_bytes() + raw.len(),
            ToGame::SocketConnected | ToGame::Connected(_) | ToGame::Disconnected(_) => 0,
        }
}

/// What the fields of a 1.8.9 packet hold. A packet left out has none that can be large: numbers,
/// and texts of at most a few dozen characters.
fn packet_bytes(packet: &S2CPlay) -> usize {
    match packet {
        S2CPlay::Chat(chat) => text(&chat.component),
        S2CPlay::EntityEquipment(equipment) => item(equipment.item.as_ref()),
        S2CPlay::SpawnPlayer(player) => metadata(&player.metadata),
        S2CPlay::SpawnMob(mob) => metadata(&mob.metadata),
        S2CPlay::EntityMetadata(update) => metadata(&update.metadata),
        S2CPlay::DestroyEntities(destroy) => list(&destroy.entity_ids, |_| 0),
        S2CPlay::EntityProperties(entity) => list(&entity.properties, |property| {
            text(&property.key) + list(&property.modifiers, |_| 0)
        }),
        S2CPlay::ChunkData(chunk) => list(&chunk.data, |_| 0),
        S2CPlay::MultiBlockChange(change) => list(&change.changes, |_| 0),
        S2CPlay::MapChunkBulk(bulk) => list(&bulk.columns, |column| list(&column.data, |_| 0)),
        S2CPlay::Explosion(explosion) => list(&explosion.affected_blocks, |_| 0),
        S2CPlay::SoundEffect(sound) => text(&sound.sound_name),
        S2CPlay::Particles(particles) => list(&particles.extra_data, |_| 0),
        S2CPlay::OpenWindow(window) => text(&window.window_title),
        S2CPlay::SetSlot(slot) => item(slot.item.as_ref()),
        S2CPlay::WindowItems(window) => list(&window.items, |stack| item(stack.as_ref())),
        S2CPlay::UpdateSign(sign) => sign.lines.iter().map(text).sum(),
        S2CPlay::Maps(map) => {
            let pixels = map.update.as_ref();
            list(&map.icons, |_| 0) + pixels.map_or(0, |update| list(&update.data, |_| 0))
        }
        S2CPlay::UpdateTileEntity(tile) => compound(tile.nbt.as_ref()),
        S2CPlay::UpdateEntityNBT(entity) => compound(entity.tag.as_ref()),
        S2CPlay::Statistics(statistics) => list(&statistics.entries, |entry| text(&entry.stat_id)),
        S2CPlay::PlayerListItem(update) => player_list_bytes(update),
        S2CPlay::TabComplete(complete) => list(&complete.matches, text),
        S2CPlay::Teams(teams) => match &teams.action {
            s2c::TeamsAction::Create { players, .. }
            | s2c::TeamsAction::AddPlayers { players }
            | s2c::TeamsAction::RemovePlayers { players } => list(players, text),
            _ => 0,
        },
        S2CPlay::PluginMessage(message) => list(&message.data, |_| 0),
        S2CPlay::CombatEvent(s2c::CombatEvent::EntityDead { death_message, .. }) => {
            text(death_message)
        }
        S2CPlay::Title(
            s2c::Title::SetTitle { text: shown } | s2c::Title::SetSubtitle { text: shown },
        ) => text(shown),
        S2CPlay::PlayerListHeaderFooter(tab) => text(&tab.header) + text(&tab.footer),
        S2CPlay::ResourcePackSend(pack) => text(&pack.url) + text(&pack.hash),
        _ => 0,
    }
}

fn player_list_bytes(update: &s2c::PlayerListItem) -> usize {
    match update {
        s2c::PlayerListItem::AddPlayer(players) => list(players, |player| {
            let profile = list(&player.properties, |property| {
                text(&property.name) + text(&property.value) + optional(&property.signature)
            });
            profile + text(&player.username) + optional(&player.display_name)
        }),
        s2c::PlayerListItem::UpdateGameMode(players) => list(players, |_| 0),
        s2c::PlayerListItem::UpdateLatency(players) => list(players, |_| 0),
        s2c::PlayerListItem::UpdateDisplayName(players) => {
            list(players, |player| optional(&player.display_name))
        }
        s2c::PlayerListItem::RemovePlayer(players) => list(players, |_| 0),
    }
}

/// [`packet_bytes`] for a 1.7.10 packet.
fn packet_v5_bytes(packet: &S2CPlay5) -> usize {
    match packet {
        S2CPlay5::Chat(chat) => text(&chat.component),
        S2CPlay5::EntityEquipment(equipment) => item(equipment.item.as_ref()),
        S2CPlay5::SpawnPlayer(player) => {
            let profile = list(&player.properties, |property| {
                text(&property.name) + text(&property.value) + text(&property.signature)
            });
            profile + metadata_v5(&player.metadata)
        }
        S2CPlay5::SpawnMob(mob) => metadata_v5(&mob.metadata),
        S2CPlay5::EntityMetadata(update) => metadata_v5(&update.metadata),
        S2CPlay5::DestroyEntities(destroy) => list(&destroy.entity_ids, |_| 0),
        S2CPlay5::EntityProperties(entity) => list(&entity.properties, |property| {
            text(&property.key) + list(&property.modifiers, |_| 0)
        }),
        S2CPlay5::ChunkData(chunk) => list(&chunk.compressed, |_| 0) + list(&chunk.data, |_| 0),
        S2CPlay5::MultiBlockChange(change) => {
            change.data.as_ref().map_or(0, |data| list(data, |_| 0))
        }
        S2CPlay5::MapChunkBulk(bulk) => {
            list(&bulk.compressed, |_| 0) + list(&bulk.columns, |column| list(&column.data, |_| 0))
        }
        S2CPlay5::Explosion(explosion) => list(&explosion.offsets, |_| 0),
        S2CPlay5::SoundEffect(sound) => text(&sound.sound_name),
        S2CPlay5::OpenWindow(window) => text(&window.title),
        S2CPlay5::SetSlot(slot) => item(slot.item.as_ref()),
        S2CPlay5::WindowItems(window) => list(&window.items, |stack| item(stack.as_ref())),
        S2CPlay5::Maps(map) => list(&map.data, |_| 0),
        S2CPlay5::UpdateTileEntity(tile) => compound(tile.nbt.as_ref()),
        S2CPlay5::Statistics(statistics) => list(&statistics.entries, |(name, _)| text(name)),
        S2CPlay5::TabComplete(complete) => list(&complete.matches, text),
        S2CPlay5::Teams(teams) => list(&teams.players, text),
        S2CPlay5::PluginMessage(message) => list(&message.data, |_| 0),
        _ => 0,
    }
}

/// What `bytes` on the heap take, nothing for none.
fn allocation(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        bytes + ALLOCATION_BYTES
    }
}

/// A list's own room, and what `each` of its items holds besides.
fn list<T>(items: &Vec<T>, each: impl Fn(&T) -> usize) -> usize {
    allocation(items.capacity() * std::mem::size_of::<T>()) + items.iter().map(each).sum::<usize>()
}

fn text(text: &String) -> usize {
    allocation(text.capacity())
}

fn optional(shown: &Option<String>) -> usize {
    shown.as_ref().map_or(0, text)
}

fn compound(nbt: Option<&mc_nbt::NbtCompound>) -> usize {
    nbt.map_or(0, mc_nbt::NbtCompound::heap_bytes)
}

fn item(stack: Option<&ItemStack>) -> usize {
    compound(stack.and_then(|stack| stack.nbt.as_ref()))
}

fn metadata(entries: &Vec<MetadataEntry>) -> usize {
    list(entries, |entry| match &entry.value {
        MetadataValue::String(value) => text(value),
        MetadataValue::ItemStack(stack) => item(stack.as_ref()),
        _ => 0,
    })
}

fn metadata_v5(entries: &Vec<MetadataEntry5>) -> usize {
    list(entries, |entry| match &entry.value {
        MetadataValue5::String(value) => text(value),
        MetadataValue5::ItemStack(stack) => item(stack.as_ref()),
        _ => 0,
    })
}

#[cfg(test)]
mod tests {
    use mc_nbt::{Nbt, NbtCompound};
    use mc_protocol::packet::Packet as _;
    use mc_protocol::PacketBuffer;

    use super::*;
    use crate::sync::prebuild::PrebuildingChunkPacket;

    /// `body` read as the packet `id`, as the connection task reads it.
    fn decoded(id: i32, body: &[u8]) -> ToGame {
        let mut buf = PacketBuffer::from_slice(body);
        let packet = S2CPlay::read(id, &mut buf).expect("decodable");
        assert!(buf.is_empty());
        ToGame::Packet(packet)
    }

    /// Packets, and what each of them holds once it is decoded.
    #[test]
    fn a_packet_counts_for_what_it_holds_not_for_what_it_was_on_the_wire() {
        // A list of texts.
        let mut texts = PacketBuffer::new();
        texts.write_varint(1_000_000);
        let mut body = texts.as_slice().to_vec();
        body.resize(body.len() + 1_000_000, 0);
        let complete = decoded(s2c::TabComplete::ID, &body);
        assert!(message_bytes(&complete) >= 1_000_000 * std::mem::size_of::<String>());

        // A tag list, on a tile entity.
        let mut nbt = NbtCompound::new();
        nbt.insert("a", Nbt::list(vec![Nbt::Byte(0); 200_000]));
        let tile = ToGame::Packet(S2CPlay::UpdateEntityNBT(s2c::UpdateEntityNBT {
            entity_id: 1,
            tag: Some(nbt),
        }));
        assert!(message_bytes(&tile) >= 200_000 * std::mem::size_of::<Nbt>());

        // An everyday packet counts as little as it holds.
        let time = decoded(s2c::TimeUpdate::ID, &[0; 16]);
        assert_eq!(message_bytes(&time), MESSAGE_BYTES);
        let raw = time.with_raw(Some(vec![0; 17].into_boxed_slice()));
        assert_eq!(message_bytes(&raw), MESSAGE_BYTES + 17);
    }

    /// A chunk packet counts for its data and for the columns unpacked from it, the same before
    /// and after they are.
    #[test]
    fn a_chunk_packet_counts_for_its_columns_too() {
        let data = vec![0; mc_world::expected_chunk_data_len(1, true, true)];
        let bytes = data.len();
        let packet = S2CPlay::ChunkData(mc_protocol::chunk::ChunkData {
            chunk_x: 0,
            chunk_z: 0,
            ground_up_continuous: true,
            primary_bit_mask: 1,
            data,
        });
        let job = PrebuildingChunkPacket::spawn(packet, true).expect("a background thread");
        let message = ToGame::ChunkPacket(std::sync::Arc::clone(&job));
        assert_eq!(message_bytes(&message), MESSAGE_BYTES + 2 * bytes);
        drop(job.take().expect("the packet"));
        assert_eq!(message_bytes(&message), MESSAGE_BYTES + 2 * bytes);
    }

    /// Full at the limit, and the waiting task goes on once enough was taken.
    #[tokio::test]
    async fn the_task_waits_for_room() {
        let backlog = std::sync::Arc::new(Backlog::with_limit(3 * MESSAGE_BYTES));
        for waiting in 1..=4 {
            backlog.add(&ToGame::SocketConnected);
            assert_eq!(backlog.is_full(), waiting >= 3);
        }
        let waiting = std::sync::Arc::clone(&backlog);
        let task = tokio::spawn(async move { waiting.room().await });
        tokio::task::yield_now().await;
        backlog.remove(&ToGame::SocketConnected);
        tokio::task::yield_now().await;
        assert!(!task.is_finished(), "still full");
        backlog.remove(&ToGame::SocketConnected);
        task.await.expect("room");
        for _ in 0..5 {
            // More than were counted: never below zero.
            backlog.remove(&ToGame::SocketConnected);
        }
        assert_eq!((backlog.messages(), backlog.bytes()), (0, 0));
        backlog.room().await;
    }
}
