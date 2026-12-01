//! One play session: the packets the server sends, the world they build, and
//! the local player's 20 Hz tick with the packets vanilla sends back.

use crate::{
    Res, language,
    menu::{ItemView, Menu},
};
use horizon_core::geometry::Vec3;
use horizon_protocol::{
    connection::ConnWriter,
    packets::{Empty, configuration as cfg, play},
    registry::{Dynamic, ceil_log2},
    text::{self, Language},
};
use sb_physics::{BlockFacts, BlockTags, Keys, Player, PositionSender};
use sb_world::{BlockTable, World, store::Store, trace::Trace};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// Another entity as the client last heard of it.
#[derive(Clone, Debug)]
pub struct Entity {
    pub kind: i32,
    /// Position at the start of this client tick, and the newest one.
    pub previous: [f64; 3],
    pub position: [f64; 3],
    /// Degrees.
    pub yaw: f32,
    pub invisible: bool,
}

fn angle(b: i8) -> f32 {
    f32::from(b) * 360.0 / 256.0
}

/// What a play session saw.
#[derive(Debug, Default)]
pub struct PlayStats {
    pub packets: u32,
    pub decode_errors: u32,
    pub chunks: u32,
}

pub struct Session<'a> {
    pub registries: Dynamic,
    /// Block table and facts: without them there is no world and no physics.
    pub blocks: Option<(&'a BlockTable, Option<&'a BlockFacts>)>,
    pub world: Option<World>,
    pub player: Option<Player>,
    /// Block tags as the server sent them (movement rules).
    pub tags: Option<BlockTags>,
    /// Remembered chunks on disk: (root folder, server key).
    pub cache: Option<(PathBuf, String)>,
    store: Option<Store>,
    last_save: Instant,
    pub record: Option<Trace>,
    pub recording: bool,
    pub stats: PlayStats,
    /// Chat and system lines received, newest last.
    pub chat: Vec<String>,
    /// The open menu, if any.
    pub menu: Option<Menu>,
    /// The player's inventory (container 0): 46 slots, hotbar at 36-44.
    pub inventory: Vec<Option<ItemView>>,
    /// The same slots as the server sent them (components, for tools).
    pub(crate) inventory_raw: Vec<Option<horizon_protocol::item::Stack>>,
    inventory_state: i32,
    /// Breaking and using blocks.
    pub interaction: crate::interact::Interaction,
    /// Selected hotbar slot (0-8).
    pub selected: u8,
    /// The player's health; at 0 the player is dead until it respawns.
    pub health: f32,
    /// Respawn by itself when dead (the command-line client).
    pub auto_respawn: bool,
    respawn_sent: bool,
    pub(crate) sequence: i32,
    /// Every other entity the server told us about, by id.
    pub entities: std::collections::HashMap<i32, Entity>,
    sender: PositionSender,
    loaded_sent: bool,
    dimension: String,
    /// Bumped on every new level (login, respawn, dimension change).
    pub level: u32,
    /// Bumped on every server teleport (it also sets the look).
    pub teleports: u32,
    biome_bits: u8,
    start: Instant,
    lang: Language,
}

impl<'a> Session<'a> {
    pub fn new(registries: Dynamic, blocks: Option<(&'a BlockTable, Option<&'a BlockFacts>)>) -> Self {
        let biome_bits = ceil_log2(registries.len("minecraft:worldgen/biome"));
        let tags = blocks.map(|(table, _)| BlockTags::new(table, |tag| registries.tag("minecraft:block", tag)));
        Self {
            registries,
            blocks,
            world: None,
            player: None,
            tags,
            cache: None,
            store: None,
            last_save: Instant::now(),
            record: None,
            recording: false,
            stats: PlayStats::default(),
            chat: Vec::new(),
            entities: std::collections::HashMap::new(),
            menu: None,
            inventory: vec![None; 46],
            inventory_raw: vec![None; 46],
            inventory_state: 0,
            interaction: Default::default(),
            selected: 0,
            health: 20.0,
            auto_respawn: false,
            respawn_sent: false,
            sequence: 0,
            sender: PositionSender::default(),
            loaded_sent: false,
            dimension: String::new(),
            level: 0,
            teleports: 0,
            biome_bits,
            start: Instant::now(),
            lang: language(),
        }
    }

    /// A new level (login, respawn, dimension change): save the old one's
    /// remembered chunks, start an empty world, load this one's from disk.
    fn new_level(&mut self, dimension_type: i32, dimension: &str) -> Res<()> {
        self.dimension = dimension.to_owned();
        self.level += 1;
        self.entities.clear();
        let Some((table, _)) = self.blocks else { return Ok(()) };
        if let (Some(old), Some(s)) = (self.world.as_mut(), self.store.as_ref()) {
            s.save(old)?;
        }
        let d = self.registries.dimension(dimension_type);
        let mut fresh = World::new(d.min_y, d.height, table.global_bits(), self.biome_bits);
        self.store = None;
        if let Some((root, server)) = &self.cache {
            fresh.remember = true;
            let s = Store::open(root, &format!("{server}/{dimension}"), table, d.min_y, d.height)?;
            let loaded = s.load_into(&mut fresh)?;
            println!("cache: {loaded} remembered columns for {dimension}");
            self.store = Some(s);
        }
        if self.recording && self.record.is_none() {
            self.record = Some(Trace::new(sb_world::trace::Header {
                min_y: d.min_y,
                height: d.height,
                global_bits: table.global_bits(),
                biome_bits: self.biome_bits,
                note: dimension.to_owned(),
            }));
        }
        self.world = Some(fresh);
        Ok(())
    }

    /// Handle one clientbound play packet.
    pub fn handle(&mut self, c: &mut ConnWriter, id: i32, payload: &[u8]) -> Res<()> {
        self.stats.packets += 1;
        if let Some(t) = &mut self.record {
            t.push(self.start.elapsed().as_millis() as u32, id, payload);
        }
        let packet = match play::Clientbound::decode(id, payload) {
            Ok(p) => p,
            Err(_) => {
                self.stats.decode_errors += 1;
                return Ok(());
            }
        };
        match &packet {
            play::Clientbound::Login(p) => {
                println!("joined {} as entity {}", p.spawn.dimension, p.player_id);
                self.new_level(p.spawn.dimension_type, &p.spawn.dimension)?;
                let mut player = Player::new(p.player_id);
                player.game_mode = p.spawn.game_type;
                player.fast_lava = p.spawn.dimension == "minecraft:the_nether";
                self.player = Some(player);
                self.sender = PositionSender::default();
                self.loaded_sent = false;
            }
            play::Clientbound::Respawn(p) => {
                self.new_level(p.spawn.dimension_type, &p.spawn.dimension)?;
                if let Some(old) = self.player.take() {
                    let mut player = Player::new(old.entity_id);
                    player.game_mode = p.spawn.game_type;
                    player.fast_lava = p.spawn.dimension == "minecraft:the_nether";
                    self.player = Some(player);
                }
                self.loaded_sent = false;
            }
            // ClientPacketListener.handleMovePlayer: apply the (possibly
            // relative) position and look, confirm the teleport with where it
            // put the player, and make that the new movement baseline.
            play::Clientbound::PlayerPosition(p) => {
                use play::relative as rel;
                let Some(player) = &mut self.player else { return Ok(()) };
                let pick = |bit: i32, base: f64, v: f64| if p.relatives & bit != 0 { base + v } else { v };
                let old = player.position;
                player.position = Vec3::new(
                    pick(rel::X, old.x, p.position[0]),
                    pick(rel::Y, old.y, p.position[1]),
                    pick(rel::Z, old.z, p.position[2]),
                );
                player.yaw = if p.relatives & rel::Y_ROT != 0 { player.yaw + p.yaw } else { p.yaw };
                let base_pitch = if p.relatives & rel::X_ROT != 0 { player.pitch } else { 0.0 };
                player.pitch = (base_pitch + p.pitch).clamp(-90.0, 90.0);
                // Velocity: relative components add to the old one.
                let v = player.velocity;
                player.velocity = Vec3::new(
                    pick(rel::DELTA_X, v.x, p.delta[0]),
                    pick(rel::DELTA_Y, v.y, p.delta[1]),
                    pick(rel::DELTA_Z, v.z, p.delta[2]),
                );
                let at = player.position;
                self.teleports += 1;
                c.send(
                    &play::Serverbound::AcceptTeleportation(play::AcceptTeleportation {
                        id: p.teleport,
                        x: at.x,
                        y: at.y,
                        z: at.z,
                        yaw: player.yaw,
                        pitch: player.pitch,
                    })
                    .encode(),
                )?;
            }
            play::Clientbound::UpdateAttributes(p) => {
                if let Some(player) = self.player.as_mut().filter(|pl| pl.entity_id == p.id) {
                    for snap in &p.values {
                        let mods = snap.modifiers.iter().map(|m| (m.id.clone(), m.amount, m.operation)).collect();
                        if let Ok(id) = usize::try_from(snap.attribute) {
                            player.set_attribute(id, snap.base, mods);
                        }
                    }
                }
            }
            play::Clientbound::UpdateMobEffect(p) => {
                let name = self.effect_name(p.effect);
                if let Some(player) = self.player.as_mut().filter(|pl| pl.entity_id == p.id) {
                    player.effects.set(name, Some(p.amplifier));
                }
            }
            play::Clientbound::RemoveMobEffect(p) => {
                let name = self.effect_name(p.effect);
                if let Some(player) = self.player.as_mut().filter(|pl| pl.entity_id == p.id) {
                    player.effects.set(name, None);
                }
            }
            play::Clientbound::SetHealth(p) => {
                if let Some(player) = &mut self.player {
                    player.food = p.food;
                }
                self.health = p.health;
                if !self.dead() {
                    self.respawn_sent = false;
                } else if self.auto_respawn && !self.respawn_sent {
                    println!("died; respawning");
                    self.respawn(c)?;
                }
            }
            // ClientboundGameEventPacket 3: the game mode changed.
            play::Clientbound::GameEvent(p) if p.event == 3 => {
                if let Some(player) = &mut self.player {
                    player.game_mode = p.param as i32;
                }
            }
            play::Clientbound::PlayerAbilities(p) => {
                if let Some(player) = &mut self.player {
                    player.flying = p.flags & 2 != 0;
                    player.may_fly = p.flags & 4 != 0;
                }
            }
            play::Clientbound::AddEntity(p) => {
                self.entities.insert(p.id, Entity {
                    kind: p.kind,
                    previous: p.position,
                    position: p.position,
                    yaw: angle(p.yaw),
                    invisible: false,
                });
            }
            play::Clientbound::RemoveEntities(p) => {
                for id in &p.ids {
                    self.entities.remove(id);
                }
            }
            play::Clientbound::MoveEntityPos(play::MoveEntityPos(m))
            | play::Clientbound::MoveEntityPosRot(play::MoveEntityPosRot(m))
            | play::Clientbound::MoveEntityRot(play::MoveEntityRot(m)) => {
                if let Some(e) = self.entities.get_mut(&m.id) {
                    if let Some(play::VecDelta::Linear(d)) = &m.delta {
                        e.position = play::VecDelta::apply(e.position, *d);
                    } else if let Some(play::VecDelta::Stepped(steps)) = &m.delta {
                        for (d, _) in steps {
                            e.position = play::VecDelta::apply(e.position, *d);
                        }
                    }
                    if let Some((yaw, _)) = m.rotation {
                        e.yaw = angle(yaw);
                    }
                }
            }
            play::Clientbound::EntityPositionSync(p) => {
                if let Some(e) = self.entities.get_mut(&p.id) {
                    e.position = p.path.end();
                    e.yaw = p.yaw;
                }
            }
            play::Clientbound::TeleportEntity(p) => {
                use play::relative as rel;
                if let Some(e) = self.entities.get_mut(&p.id) {
                    let pick = |bit: i32, base: f64, v: f64| if p.relatives & bit != 0 { base + v } else { v };
                    e.position = [
                        pick(rel::X, e.position[0], p.position[0]),
                        pick(rel::Y, e.position[1], p.position[1]),
                        pick(rel::Z, e.position[2], p.position[2]),
                    ];
                    e.yaw = if p.relatives & rel::Y_ROT != 0 { e.yaw + p.yaw } else { p.yaw };
                }
            }
            // Entity data index 0 is the shared flags byte; 0x20 = invisible
            // (SkyBlock's floating text is invisible armor stands).
            play::Clientbound::SetEntityData(p) => {
                if let Some(e) = self.entities.get_mut(&p.id) {
                    for (index, _, value) in &p.values {
                        if *index == 0
                            && let horizon_protocol::entity_data::Value::Byte(flags) = value
                        {
                            e.invisible = flags & 0x20 != 0;
                        }
                    }
                }
            }
            // ClientboundSetPlayerInventoryPacket: Inventory indices (hotbar
            // 0-8, main 9-35, armour 36-39, offhand 40) into menu slots.
            play::Clientbound::SetPlayerInventory(p) => {
                let slot = match p.slot {
                    0..=8 => Some(36 + p.slot as usize),
                    9..=35 => Some(p.slot as usize),
                    36..=39 => Some(8 - (p.slot as usize - 36)),
                    40 => Some(45),
                    _ => None,
                };
                if let Some(slot) = slot {
                    let names = self.item_names();
                    self.inventory[slot] = p.item.as_ref().map(|s| ItemView::of(s, names));
                    self.inventory_raw[slot].clone_from(&p.item);
                }
            }
            play::Clientbound::BlockChangedAck(p) => self.acknowledge(p.sequence),
            play::Clientbound::OpenScreen(p) => {
                self.menu = Some(Menu {
                    container: p.container,
                    kind: p.menu,
                    title: crate::menu::spans(&p.title),
                    ..Menu::default()
                });
            }
            play::Clientbound::ContainerSetContent(p) => {
                let names = self.item_names();
                let views: Vec<Option<ItemView>> =
                    p.items.iter().map(|s| s.as_ref().map(|s| ItemView::of(s, names))).collect();
                if p.container == 0 {
                    self.inventory = views;
                    self.inventory.resize(46, None);
                    self.inventory_raw = p.items.clone();
                    self.inventory_raw.resize(46, None);
                    self.inventory_state = p.state;
                } else if let Some(m) = self.menu.as_mut().filter(|m| m.container == p.container) {
                    m.slots = views;
                    m.raw = p.items.clone();
                    m.state = p.state;
                }
            }
            play::Clientbound::ContainerSetSlot(p) => {
                let names = self.item_names();
                let view = p.item.as_ref().map(|s| ItemView::of(s, names));
                let slot = p.slot as usize;
                if p.container == 0 {
                    if let Some(s) = self.inventory.get_mut(slot) {
                        *s = view;
                    }
                    if let Some(s) = self.inventory_raw.get_mut(slot) {
                        s.clone_from(&p.item);
                    }
                    self.inventory_state = p.state;
                } else if let Some(m) = self.menu.as_mut().filter(|m| m.container == p.container) {
                    if m.slots.len() <= slot {
                        m.slots.resize(slot + 1, None);
                        m.raw.resize(slot + 1, None);
                    }
                    m.slots[slot] = view;
                    m.raw[slot] = p.item.clone();
                    m.state = p.state;
                }
            }
            play::Clientbound::ContainerClose(p) => {
                if self.menu.as_ref().is_some_and(|m| m.container == p.container) {
                    self.menu = None;
                }
            }
            play::Clientbound::SetHeldSlot(p) => {
                self.selected = p.slot.clamp(0, 8) as u8;
            }
            play::Clientbound::KeepAlive(p) => {
                c.send(&play::Serverbound::KeepAlive(cfg::KeepAlive { id: p.id }).encode())?
            }
            play::Clientbound::Ping(p) => c.send(&play::Serverbound::Pong(cfg::Ping { id: p.id }).encode())?,
            // The server waits for this before sending the next batch. 64 is
            // vanilla's ceiling, and what Horizon sends.
            play::Clientbound::ChunkBatchFinished(_) => c.send(
                &play::Serverbound::ChunkBatchReceived(play::ChunkBatchReceived { chunks_per_tick: 64.0 }).encode(),
            )?,
            play::Clientbound::LevelChunkWithLight(_) => self.stats.chunks += 1,
            play::Clientbound::SystemChat(p) if !p.overlay => {
                let line = text::plain(&p.content, &self.lang);
                println!("chat: {line}");
                self.chat.push(line);
            }
            play::Clientbound::Disconnect(p) => {
                return Err(format!("disconnected: {}", text::plain(&p.reason, &self.lang)).into());
            }
            _ => {}
        }
        if let Some(w) = &mut self.world {
            w.apply(&packet)?;
            if !self.interaction_predicted_empty()
                && matches!(packet, play::Clientbound::BlockUpdate(_) | play::Clientbound::SectionBlocksUpdate(_))
            {
                self.keep_predictions();
            }
            let Some(w) = &mut self.world else { return Ok(()) };
            if let Some(s) = &self.store
                && self.last_save.elapsed() >= Duration::from_secs(10)
            {
                s.save(w)?;
                self.last_save = Instant::now();
            }
        }
        Ok(())
    }

    /// One client tick (Minecraft.tick): the player moves, the server hears
    /// about it, and the tick ends with ClientTickEnd.
    pub fn tick(&mut self, c: &mut ConnWriter, keys: Keys) -> Res<()> {
        for e in self.entities.values_mut() {
            e.previous = e.position;
        }
        let Some(world) = &self.world else {
            // No world kept (no block data): still end the tick like vanilla.
            if self.player.is_some() {
                c.send(&play::Serverbound::ClientTickEnd(Empty).encode())?;
            }
            return Ok(());
        };
        let Some(player) = &mut self.player else { return Ok(()) };
        let column = ((player.position.x.floor() as i32) >> 4, (player.position.z.floor() as i32) >> 4);
        // LevelLoadTracker: PlayerLoaded once the player's chunk is there.
        if !self.loaded_sent && world.is_live(column.0, column.1) {
            self.loaded_sent = true;
            c.send(&play::Serverbound::PlayerLoaded(Empty).encode())?;
        }
        if self.loaded_sent && self.health > 0.0 {
            if let (Some((_, Some(facts))), Some(tags)) = (self.blocks, &self.tags) {
                player.tick(keys, world, facts, tags)?;
            }
            let p = &*player;
            let at = [p.position.x, p.position.y, p.position.z];
            for packet in self.sender.tick(
                p.entity_id,
                keys.flags(),
                p.sprinting,
                at,
                (p.yaw, p.pitch),
                p.ground.on_ground,
                p.collision.horizontal,
            ) {
                c.send(&packet.encode())?;
            }
        }
        c.send(&play::Serverbound::ClientTickEnd(Empty).encode())?;
        Ok(())
    }

    fn effect_name(&self, id: i32) -> &'a str {
        match self.blocks {
            Some((_, Some(facts))) => facts.effects.get(id as usize).map_or("", String::as_str),
            _ => "",
        }
    }

    fn item_names(&self) -> &'a [String] {
        match self.blocks {
            Some((_, Some(facts))) => &facts.items,
            _ => &[],
        }
    }

    /// Click a slot of the open menu (ServerboundContainerClickPacket).
    /// Like vanilla, the client predicts a pickup: the slot empties and the
    /// item goes to the cursor; the server corrects whatever it disagrees with.
    pub fn click(&mut self, c: &mut ConnWriter, slot: usize, right: bool, shift: bool) -> Res<()> {
        let Some(m) = &self.menu else { return Ok(()) };
        let stack = m.raw.get(slot).cloned().flatten();
        let hashed = stack.as_ref().map(horizon_protocol::item::Hashed::of);
        let (changed, carried) = if shift { (vec![], None) } else { (vec![(slot as i16, None)], hashed) };
        c.send(
            &play::Serverbound::ContainerClick(play::ContainerClick {
                container: m.container,
                state: m.state,
                slot: slot as i16,
                button: i8::from(right),
                input: i32::from(shift),
                changed,
                carried,
            })
            .encode(),
        )?;
        Ok(())
    }

    pub fn dead(&self) -> bool {
        self.health <= 0.0
    }

    /// The death screen's Respawn (ServerboundClientCommandPacket PERFORM_RESPAWN).
    pub fn respawn(&mut self, c: &mut ConnWriter) -> Res<()> {
        if self.respawn_sent {
            return Ok(());
        }
        self.respawn_sent = true;
        c.send(&play::Serverbound::ClientCommand(play::ClientCommand { action: 0 }).encode())?;
        Ok(())
    }

    /// Close the open menu (ServerboundContainerClosePacket).
    pub fn close_menu(&mut self, c: &mut ConnWriter) -> Res<()> {
        if let Some(m) = self.menu.take() {
            c.send(&play::Serverbound::ContainerClose(play::ContainerClose { container: m.container }).encode())?;
        }
        Ok(())
    }

    /// Use the held item (right click in the air): SkyBlock's menu star.
    pub fn use_item(&mut self, c: &mut ConnWriter) -> Res<()> {
        let Some(p) = &self.player else { return Ok(()) };
        self.sequence += 1;
        c.send(
            &play::Serverbound::UseItem(play::UseItem { hand: 0, sequence: self.sequence, yaw: p.yaw, pitch: p.pitch })
                .encode(),
        )?;
        Ok(())
    }

    /// Select a hotbar slot (0-8).
    pub fn select(&mut self, c: &mut ConnWriter, slot: u8) -> Res<()> {
        let slot = slot.min(8);
        if slot != self.selected {
            self.selected = slot;
            c.send(&play::Serverbound::SetCarriedItem(play::SetCarriedItem { slot: i16::from(slot) }).encode())?;
        }
        Ok(())
    }

    /// Run a command (without the leading slash).
    pub fn command(&mut self, c: &mut ConnWriter, command: &str) -> Res<()> {
        let command = command.trim().trim_start_matches('/');
        if !command.is_empty() {
            c.send(&play::Serverbound::ChatCommand(play::ChatCommand { command: command.into() }).encode())?;
        }
        Ok(())
    }

    /// Save remembered chunks.
    pub fn finish(&mut self) -> Res<()> {
        if let (Some(w), Some(s)) = (self.world.as_mut(), self.store.as_ref()) {
            let saved = s.save(w)?;
            println!("cache: saved {saved} columns");
        }
        Ok(())
    }

    pub fn dimension(&self) -> &str {
        &self.dimension
    }

    /// Unused text helper kept for callers formatting other components.
    pub fn plain(&self, tag: &horizon_core::nbt::Tag) -> String {
        text::plain(tag, &self.lang)
    }
}
