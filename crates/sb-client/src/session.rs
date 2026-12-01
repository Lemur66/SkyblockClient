//! One play session: the packets the server sends, the world they build, and
//! the local player's 20 Hz tick with the packets vanilla sends back.

use crate::{Res, language};
use horizon_core::geometry::Vec3;
use horizon_protocol::{
    connection::Connection,
    packets::{Empty, configuration as cfg, play},
    registry::{Dynamic, ceil_log2},
    text::{self, Language},
};
use sb_physics::{BlockFacts, Keys, Player, PositionSender};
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
    /// Remembered chunks on disk: (root folder, server key).
    pub cache: Option<(PathBuf, String)>,
    store: Option<Store>,
    last_save: Instant,
    pub record: Option<Trace>,
    pub recording: bool,
    pub stats: PlayStats,
    /// Chat and system lines received, newest last.
    pub chat: Vec<String>,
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
        Self {
            registries,
            blocks,
            world: None,
            player: None,
            cache: None,
            store: None,
            last_save: Instant::now(),
            record: None,
            recording: false,
            stats: PlayStats::default(),
            chat: Vec::new(),
            entities: std::collections::HashMap::new(),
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
    pub fn handle(&mut self, c: &mut Connection, id: i32, payload: &[u8]) -> Res<()> {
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
                self.player = Some(player);
                self.sender = PositionSender::default();
                self.loaded_sent = false;
            }
            play::Clientbound::Respawn(p) => {
                self.new_level(p.spawn.dimension_type, &p.spawn.dimension)?;
                if let Some(old) = self.player.take() {
                    let mut player = Player::new(old.entity_id);
                    player.game_mode = p.spawn.game_type;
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
            play::Clientbound::SetHealth(p) => {
                if let Some(player) = &mut self.player {
                    player.food = p.food;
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
    pub fn tick(&mut self, c: &mut Connection, keys: Keys) -> Res<()> {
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
        if self.loaded_sent {
            if let Some((_, Some(facts))) = self.blocks {
                player.tick(keys, world, facts)?;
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
