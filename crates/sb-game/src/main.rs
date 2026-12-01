//! SkyblockClient: the game window.
//!
//!     skyblockclient <host[:port]> [--offline <name>] [--data <folder>] [--cache <folder>]
//!                    [--view-distance n]
//!
//! Without `--offline` it signs in with a Microsoft account (device code).
//! `--data` holds blocks.json and block_facts.json (default: next to the
//! program); `--cache` holds remembered chunks (default: `cache` next to it).
//!
//! Threads: the network thread owns the connection, the world and the
//! player's 20 Hz tick; mesh workers turn changed sections into quads; the
//! main thread only draws, interpolating the player between ticks.

mod ui;

use glam::{DVec3, IVec3};
use sb_client::menu::{ItemView, Menu};
use horizon_protocol::connection::Connection;
use sb_client::{Identity, Session, configure, login};
use sb_mesh::{Mesher, SectionMesh, Shapes};
use sb_physics::{BlockFacts, Keys};
use sb_render::{Camera, FrameStats, Renderer, palette, wanted_features, wanted_limits};
use sb_world::{BlockTable, world::SectionKey};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::{CursorGrabMode, Window, WindowId},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const TICK: Duration = Duration::from_millis(50);

/// What the window tells the network thread.
#[derive(Default)]
struct Controls {
    keys: Keys,
    /// Mouse buttons; presses pile up until the next tick takes them.
    buttons: sb_client::Buttons,
    /// Degrees, Minecraft's convention (yaw 0 = +Z, 90 = -X; pitch + = down).
    yaw: f32,
    pitch: f32,
}

/// What the network thread tells the window.
#[derive(Default, Clone)]
struct View {
    previous: [f64; 3],
    current: [f64; 3],
    eye: f64,
    tick_at: Option<Instant>,
    /// Set when the server teleported the player: the window adopts this look.
    look: Option<(f32, f32)>,
    teleports: u32,
    live: usize,
    columns: usize,
    dimension: String,
    chat: Vec<String>,
    error: Option<String>,
    /// Visible entities: (type id, position at the last tick start, newest position, yaw).
    entities: Vec<(i32, [f64; 3], [f64; 3], f32)>,
    menu: Option<Menu>,
    hotbar: Vec<Option<ItemView>>,
    selected: u8,
    dead: bool,
    /// The block the crosshair is on (position, outline bounds) and how far
    /// a break of it is.
    target: Option<([i32; 3], [f64; 6])>,
    breaking: Option<f32>,
}

/// What the window asks the network thread to do.
enum Action {
    Click { slot: usize, right: bool, shift: bool },
    CloseMenu,
    Select(u8),
    Command(String),
    Respawn,
}

struct Shared {
    actions: Mutex<Vec<Action>>,
    controls: Mutex<Controls>,
    view: Mutex<View>,
    running: AtomicBool,
}

/// Mesh work and results.
struct Job {
    key: SectionKey,
    origin: IVec3,
    level: u32,
    seq: u64,
    states: Box<[u16; sb_mesh::PADDED]>,
}

enum Update {
    Mesh { key: SectionKey, origin: IVec3, level: u32, seq: u64, mesh: SectionMesh },
    Remove { key: SectionKey, level: u32, seq: u64 },
    Level(u32),
}

/// The outline of a block's bounds `b` (block-local min/max) as thin boxes.
fn outline(out: &mut Vec<sb_render::EntityBox>, pos: [i32; 3], b: [f64; 6]) {
    const T: f64 = 0.012;
    const E: f64 = 0.002;
    let o = [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])];
    let (x0, y0, z0) = (o[0] + b[0] - E, o[1] + b[1] - E, o[2] + b[2] - E);
    let (x1, y1, z1) = (o[0] + b[3] + E, o[1] + b[4] + E, o[2] + b[5] + E);
    let color = 0xff10_1010;
    let mut edge = |feet: DVec3, w: f64, h: f64, d: f64| {
        out.push(sb_render::EntityBox { feet, width: w as f32, height: h as f32, yaw: 0.0, color, depth: d as f32 });
    };
    for x in [x0, x1] {
        for z in [z0, z1] {
            edge(DVec3::new(x, y0, z), T, y1 - y0, T);
        }
    }
    for y in [y0, y1] {
        for z in [z0, z1] {
            edge(DVec3::new((x0 + x1) / 2.0, y - T / 2.0, z), x1 - x0 + T, T, T);
        }
        for x in [x0, x1] {
            edge(DVec3::new(x, y - T / 2.0, (z0 + z1) / 2.0), T, T, z1 - z0 + T);
        }
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        eprintln!("press Enter to close");
        let _ = std::io::stdin().read_line(&mut String::new());
        std::process::exit(1);
    }
}

fn run() -> Res<()> {
    let args: Vec<String> = std::env::args().collect();
    let Some(address) = args.get(1).filter(|a| !a.starts_with("--")).cloned() else {
        eprintln!("usage: skyblockclient <host[:port]> [--offline <name>] [--data <folder>] [--cache <folder>]");
        std::process::exit(2);
    };
    let here = std::env::current_exe()?.parent().map(PathBuf::from).unwrap_or_default();
    let data = flag(&args, "--data").map(PathBuf::from).unwrap_or_else(|| here.clone());
    let cache = flag(&args, "--cache").map(PathBuf::from).unwrap_or_else(|| here.join("cache"));
    let view_distance: i8 = flag(&args, "--view-distance").and_then(|v| v.parse().ok()).unwrap_or(12);

    // Block data lives for the whole program.
    let table: &'static BlockTable = Box::leak(Box::new(BlockTable::from_blocks_json(
        &std::fs::read(data.join("blocks.json")).map_err(|e| format!("blocks.json in {}: {e}", data.display()))?,
    )?));
    let facts: &'static BlockFacts = Box::leak(Box::new(BlockFacts::from_json(
        &std::fs::read(data.join("block_facts.json")).map_err(|e| format!("block_facts.json in {}: {e}", data.display()))?,
        table,
    )?));
    let shapes: &'static Shapes = Box::leak(Box::new(Shapes::from_facts(table, &facts.boxes, |s| {
        let f = facts.get(s);
        (f.flags, f.outline as usize)
    })));

    // Sign in (or not) and join, before opening the window.
    let endpoints = sb_auth::Endpoints::live();
    let session_account;
    let who = match flag(&args, "--offline") {
        Some(name) => Identity::Offline(Box::leak(name.to_owned().into_boxed_str())),
        None => {
            session_account = sb_auth::sign_in(&endpoints, &sb_auth::client_id(), |code| {
                println!("To sign in, open {} and enter the code {}", code.verification_uri, code.user_code);
            })?;
            println!("signed in as {}", session_account.name);
            Identity::Online { endpoints: &endpoints, session: &session_account }
        }
    };
    let (host, port) = horizon_protocol::servers::parse_address(&address).ok_or("bad address")?;
    let mut c = sb_client::connect(&host, port, Duration::from_secs(10))?;
    c.reader.set_read_timeout(Some(Duration::from_secs(30)))?;
    let name = login(&mut c, &host, port, &who)?;
    println!("logged in as {name}");
    let registries = configure(&mut c, view_distance)?;
    println!("joined; opening the window");

    let shared = Arc::new(Shared {
        actions: Mutex::new(Vec::new()),
        controls: Mutex::new(Controls::default()),
        view: Mutex::new(View { eye: 1.62, ..View::default() }),
        running: AtomicBool::new(true),
    });

    // Mesh workers: all cores but two (network and render).
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(2).max(1);
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let job_rx = Arc::new(Mutex::new(job_rx));
    let (update_tx, update_rx) = mpsc::channel::<Update>();
    for _ in 0..workers {
        let (rx, tx) = (job_rx.clone(), update_tx.clone());
        std::thread::spawn(move || {
            let mut mesher = Mesher::default();
            loop {
                let job = match rx.lock().map(|r| r.recv()) {
                    Ok(Ok(job)) => job,
                    _ => return,
                };
                let mut mesh = SectionMesh::default();
                mesher.mesh_from(&job.states, shapes, &mut mesh);
                let update = Update::Mesh { key: job.key, origin: job.origin, level: job.level, seq: job.seq, mesh };
                if tx.send(update).is_err() {
                    return;
                }
            }
        });
    }

    // Network thread.
    {
        let shared = shared.clone();
        let cache_key = address.clone();
        std::thread::spawn(move || {
            let result = network(c, registries, table, facts, cache, cache_key, &shared, job_tx, update_tx);
            if let Err(e) = result {
                eprintln!("connection: {e}");
                shared.view.lock().unwrap().error = Some(e.to_string());
            }
            shared.running.store(false, Ordering::SeqCst);
        });
    }

    let event_loop = EventLoop::new()?;
    let mut app = App {
        shared,
        updates: update_rx,
        colors: palette::colors(table),
        flags: sb_render::block_flags(table),
        facts,
        entity_colors: facts
            .entities
            .iter()
            .map(|e| e.as_ref().map_or(0xff969696, |e| palette::entity_color(&e.name)))
            .collect(),
        gpu: None,
        keys: HashSet::new(),
        grabbed: false,
        yaw: 0.0,
        pitch: 0.0,
        teleports_seen: 0,
        level: 0,
        applied: HashMap::new(),
        frames: 0,
        window_start: Instant::now(),
        last: Instant::now(),
        worst: Duration::ZERO,
        stats: FrameStats::default(),
        chat_shown: 0,
        font: sb_render::ui::Font::new(),
        cursor: (0.0, 0.0),
        typing: None,
        menu_open: false,
        hovered: None,
        dead: false,
        mouse: (false, false),
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn network(
    c: Connection,
    registries: horizon_protocol::registry::Dynamic,
    table: &'static BlockTable,
    facts: &'static BlockFacts,
    cache: PathBuf,
    cache_key: String,
    shared: &Shared,
    jobs: mpsc::Sender<Job>,
    updates: mpsc::Sender<Update>,
) -> Res<()> {
    let mut session = Session::new(registries, Some((table, Some(facts))));
    session.cache = Some((cache, cache_key));
    let (incoming, mut c) = sb_client::split(c)?;
    let mut mesher = Mesher::default();
    let mut next_tick = Instant::now() + TICK;
    let mut level = 0;
    let mut seq: u64 = 0;
    let mut teleports = 0;
    while shared.running.load(Ordering::SeqCst) {
        // Wait up to 2 ms for the server, then take whatever else is queued.
        let wait = next_tick.saturating_duration_since(Instant::now()).min(Duration::from_millis(2));
        if let Some((id, payload)) = incoming.next(wait)? {
            session.handle(&mut c, id, &payload)?;
            for _ in 0..512 {
                let Some((id, payload)) = incoming.try_next()? else { break };
                session.handle(&mut c, id, &payload)?;
            }
        }
        let actions: Vec<Action> = std::mem::take(&mut *shared.actions.lock().unwrap());
        for a in actions {
            match a {
                Action::Click { slot, right, shift } => session.click(&mut c, slot, right, shift)?,
                Action::CloseMenu => session.close_menu(&mut c)?,
                Action::Select(i) => session.select(&mut c, i)?,
                Action::Command(cmd) => session.command(&mut c, &cmd)?,
                Action::Respawn => session.respawn(&mut c)?,
            }
        }
        if session.level != level {
            level = session.level;
            let _ = updates.send(Update::Level(level));
        }
        // A server teleport also sets the look: hand it to the window.
        if session.teleports != teleports {
            teleports = session.teleports;
            if let Some(p) = &session.player {
                let mut v = shared.view.lock().unwrap();
                v.look = Some((p.yaw, p.pitch));
                v.teleports = teleports;
                v.previous = [p.position.x, p.position.y, p.position.z];
                v.current = v.previous;
            }
        }
        while Instant::now() >= next_tick {
            next_tick += TICK;
            let (keys, buttons) = {
                let mut ctl = shared.controls.lock().unwrap();
                if let Some(p) = &mut session.player
                    && shared.view.lock().unwrap().look.is_none()
                {
                    p.yaw = ctl.yaw;
                    p.pitch = ctl.pitch.clamp(-90.0, 90.0);
                }
                let buttons = ctl.buttons;
                ctl.buttons.attack_presses = 0;
                ctl.buttons.use_presses = 0;
                (ctl.keys, buttons)
            };
            let before = session.player.as_ref().map(|p| [p.position.x, p.position.y, p.position.z]);
            // Minecraft.tick: the mouse buttons act before the player moves.
            session.interact(&mut c, buttons)?;
            session.tick(&mut c, keys)?;
            if let (Some(p), Some(before)) = (&session.player, before) {
                let mut v = shared.view.lock().unwrap();
                v.previous = before;
                v.current = [p.position.x, p.position.y, p.position.z];
                v.eye = p.eye_height();
                v.tick_at = Some(Instant::now());
                v.target = session.interaction.target;
                v.breaking = session.interaction.breaking;
                v.entities.clear();
                v.entities.extend(
                    session.entities.values().filter(|e| !e.invisible).map(|e| (e.kind, e.previous, e.position, e.yaw)),
                );
            }
        }
        // Changed sections go to the mesh workers.
        if let Some(world) = &mut session.world {
            for key in world.take_dirty() {
                seq += 1;
                let origin = IVec3::new(key.x * 16, world.min_y + key.sy * 16, key.z * 16);
                mesher.gather(world, key);
                match mesher.snapshot() {
                    Some(states) => {
                        let _ = jobs.send(Job { key, origin, level, seq, states });
                    }
                    None => {
                        let _ = updates.send(Update::Remove { key, level, seq });
                    }
                }
            }
            for (x, z) in world.take_unloaded() {
                for sy in 0..world.section_count as i32 {
                    seq += 1;
                    let _ = updates.send(Update::Remove { key: SectionKey { x, sy, z }, level, seq });
                }
            }
            let mut v = shared.view.lock().unwrap();
            v.live = world.live_count();
            v.columns = world.column_count();
            v.dimension = session.dimension().to_owned();
            if !session.chat.is_empty() {
                v.chat.append(&mut session.chat);
            }
            v.menu = session.menu.clone();
            // Debug: SB_DEMO_MENU shows the inventory through the menu screen.
            if v.menu.is_none() && std::env::var_os("SB_DEMO_MENU").is_some() {
                v.menu = Some(Menu {
                    container: -1,
                    kind: 2,
                    title: vec![sb_client::menu::Span { text: "Inventory (demo)".into(), color: 0x55ffff }],
                    slots: session.inventory.get(9..36).map(<[_]>::to_vec).unwrap_or_default(),
                    ..Menu::default()
                });
            }
            v.hotbar = session.inventory.get(36..45).map(<[_]>::to_vec).unwrap_or_default();
            v.selected = session.selected;
            v.dead = session.dead();
        }
    }
    session.finish()?;
    Ok(())
}

struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    overlay: sb_render::ui::Overlay,
}

struct App {
    shared: Arc<Shared>,
    updates: mpsc::Receiver<Update>,
    colors: Vec<u32>,
    flags: Vec<u32>,
    facts: &'static BlockFacts,
    /// Entity colours by type id.
    entity_colors: Vec<u32>,
    gpu: Option<Gpu>,
    keys: HashSet<KeyCode>,
    grabbed: bool,
    yaw: f32,
    pitch: f32,
    teleports_seen: u32,
    level: u32,
    /// Newest mesh sequence applied per section.
    applied: HashMap<SectionKey, u64>,
    frames: u32,
    window_start: Instant,
    last: Instant,
    worst: Duration,
    stats: FrameStats,
    chat_shown: usize,
    font: sb_render::ui::Font,
    cursor: (f32, f32),
    /// The command line being typed, if open.
    typing: Option<String>,
    /// Whether a menu was open last frame.
    menu_open: bool,
    /// The menu slot under the cursor last frame.
    hovered: Option<usize>,
    /// The death screen is up.
    dead: bool,
    /// Left and right mouse buttons held.
    mouse: (bool, bool),
}

impl App {
    fn keys(&self) -> Keys {
        let held = |k| self.keys.contains(&k);
        Keys {
            forward: held(KeyCode::KeyW),
            backward: held(KeyCode::KeyS),
            left: held(KeyCode::KeyA),
            right: held(KeyCode::KeyD),
            jump: held(KeyCode::Space),
            shift: held(KeyCode::ShiftLeft),
            sprint: held(KeyCode::ControlLeft),
        }
    }

    fn act(&self, a: Action) {
        self.shared.actions.lock().unwrap().push(a);
    }

    fn grab(&mut self, on: bool) {
        let Some(gpu) = &self.gpu else { return };
        if on {
            let ok = gpu
                .window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| gpu.window.set_cursor_grab(CursorGrabMode::Confined));
            if ok.is_ok() {
                gpu.window.set_cursor_visible(false);
                self.grabbed = true;
            }
        } else {
            let _ = gpu.window.set_cursor_grab(CursorGrabMode::None);
            gpu.window.set_cursor_visible(true);
            self.grabbed = false;
        }
        self.push_controls();
    }

    fn push_controls(&self) {
        let mut c = self.shared.controls.lock().unwrap();
        let active = self.grabbed && self.typing.is_none() && !self.menu_open && !self.dead;
        c.keys = if active { self.keys() } else { Keys::default() };
        c.buttons.attack = active && self.mouse.0;
        c.buttons.use_held = active && self.mouse.1;
        c.yaw = self.yaw;
        c.pitch = self.pitch;
    }

    /// Apply finished meshes (at most a frame's worth of work at a time).
    fn apply_updates(&mut self) {
        let Some(gpu) = &mut self.gpu else { return };
        let deadline = Instant::now() + Duration::from_millis(3);
        while let Ok(u) = self.updates.try_recv() {
            match u {
                Update::Level(level) => {
                    self.level = level;
                    for key in self.applied.keys().copied().collect::<Vec<_>>() {
                        gpu.renderer.remove_section(key);
                    }
                    self.applied.clear();
                }
                Update::Mesh { key, origin, level, seq, mesh } => {
                    if level == self.level && self.applied.get(&key).is_none_or(|&s| s < seq) {
                        self.applied.insert(key, seq);
                        gpu.renderer.set_section(key, origin, &mesh);
                    }
                }
                Update::Remove { key, level, seq } => {
                    if level == self.level && self.applied.get(&key).is_none_or(|&s| s < seq) {
                        self.applied.insert(key, seq);
                        gpu.renderer.remove_section(key);
                    }
                }
            }
            if Instant::now() > deadline {
                break;
            }
        }
    }

    fn frame(&mut self) {
        self.apply_updates();
        let view = self.shared.view.lock().unwrap().clone();
        if view.teleports != self.teleports_seen {
            self.teleports_seen = view.teleports;
            if let Some((yaw, pitch)) = view.look {
                self.yaw = yaw;
                self.pitch = pitch;
            }
            self.shared.view.lock().unwrap().look = None;
            self.push_controls();
        }
        for line in &view.chat[self.chat_shown.min(view.chat.len())..] {
            println!("[chat] {line}");
        }
        self.chat_shown = view.chat.len();
        // A menu opening frees the mouse; closing takes it back.
        let open = view.menu.is_some() || view.dead;
        if open != self.menu_open {
            self.menu_open = open;
            self.grab(!open);
        }
        let Some(gpu) = &mut self.gpu else { return };
        if !self.shared.running.load(Ordering::SeqCst) {
            gpu.window.set_title(&format!(
                "SkyblockClient | disconnected: {}",
                view.error.as_deref().unwrap_or("connection closed")
            ));
        }
        // Interpolate between the last two ticks, like vanilla's partial tick.
        let t = view.tick_at.map_or(1.0, |at| (at.elapsed().as_secs_f64() / TICK.as_secs_f64()).min(1.0));
        let lerp = |a: f64, b: f64| a + (b - a) * t;
        let pos = DVec3::new(
            lerp(view.previous[0], view.current[0]),
            lerp(view.previous[1], view.current[1]) + view.eye,
            lerp(view.previous[2], view.current[2]),
        );
        let texture = match gpu.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                gpu.surface.configure(gpu.renderer.device(), &gpu.config);
                return;
            }
            _ => return,
        };
        let target = texture.texture.create_view(&Default::default());
        let camera = Camera {
            pos,
            yaw: self.yaw.to_radians(),
            pitch: self.pitch.to_radians(),
            fov_y: 70f32.to_radians(),
            aspect: gpu.config.width as f32 / gpu.config.height as f32,
            fog: 48.0 * 16.0,
        };
        let mut boxes: Vec<sb_render::EntityBox> = view
            .entities
            .iter()
            .filter_map(|&(kind, prev, cur, yaw)| {
                let t = self.facts.entity_type(kind)?;
                Some(sb_render::EntityBox {
                    feet: DVec3::new(lerp(prev[0], cur[0]), lerp(prev[1], cur[1]), lerp(prev[2], cur[2])),
                    width: t.width,
                    height: t.height,
                    yaw,
                    color: self.entity_colors.get(kind as usize).copied().unwrap_or(0xff969696),
                    depth: 0.0,
                })
            })
            .collect();
        // The block the crosshair is on: its outline's twelve edges.
        if view.menu.is_none()
            && !view.dead
            && let Some((pos, b)) = view.target
        {
            outline(&mut boxes, pos, b);
        }
        let mut enc = gpu.renderer.device().create_command_encoder(&Default::default());
        self.stats = gpu.renderer.render_with(&mut enc, &target, gpu.config.width, gpu.config.height, &camera, &boxes);
        let (w, h) = (gpu.config.width as f32, gpu.config.height as f32);
        let mut rects = Vec::new();
        self.hovered = None;
        self.dead = view.dead;
        match &view.menu {
            _ if view.dead => ui::death(&mut rects, &self.font, w, h),
            Some(m) => self.hovered = ui::menu(&mut rects, &self.font, m, w, h, self.cursor),
            None => {
                ui::hud(&mut rects, &self.font, w, h, &view.hotbar, view.selected as usize, &view.chat, self.typing.as_deref());
                if let Some(p) = view.breaking {
                    ui::breaking(&mut rects, w, h, p);
                }
            }
        }
        gpu.overlay.draw(gpu.renderer.device(), gpu.renderer.queue(), &mut enc, &target, gpu.config.width, gpu.config.height, &rects);
        gpu.renderer.queue().submit([enc.finish()]);
        gpu.window.pre_present_notify();
        gpu.renderer.queue().present(texture);

        let now = Instant::now();
        self.worst = self.worst.max(now - self.last);
        self.last = now;
        self.frames += 1;
        if self.window_start.elapsed() >= Duration::from_secs(1) && self.shared.running.load(Ordering::SeqCst) {
            let fps = f64::from(self.frames) / self.window_start.elapsed().as_secs_f64();
            gpu.window.set_title(&format!(
                "SkyblockClient | {fps:.0} FPS (worst {:.1} ms) | {} | ({:.1}, {:.1}, {:.1}) | {} live + {} remembered chunks | {} quads, {} entities drawn",
                self.worst.as_secs_f64() * 1e3,
                view.dimension,
                view.current[0],
                view.current[1],
                view.current[2],
                view.live,
                view.columns - view.live,
                self.stats.quads,
                self.stats.entities,
            ));
            self.frames = 0;
            self.worst = Duration::ZERO;
            self.window_start = now;
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("SkyblockClient")
                        .with_inner_size(winit::dpi::PhysicalSize::new(1600, 900)),
                )
                .expect("window"),
        );
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(
            event_loop.owned_display_handle(),
        )));
        let surface = instance.create_surface(window.clone()).expect("surface");
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("no GPU adapter");
        let info = adapter.get_info();
        println!("GPU: {} ({:?})", info.name, info.backend);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: None,
            required_features: wanted_features(&adapter),
            required_limits: wanted_limits(&adapter),
            ..Default::default()
        }))
        .expect("device");
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
        let present_mode = [wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox]
            .into_iter()
            .find(|m| caps.present_modes.contains(m))
            .unwrap_or(wgpu::PresentMode::Fifo);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: Default::default(),
        };
        surface.configure(&device, &config);
        let overlay = sb_render::ui::Overlay::new(&device, format);
        let renderer = Renderer::new(device, queue, format, &self.colors, &self.flags);
        println!("click the window to play (Esc releases the mouse). WASD, Space jump, Shift sneak, Ctrl sprint.");
        println!("left click: break, right click: use or place. 1-9: hotbar. T or /: type a command.");
        self.gpu = Some(Gpu { window, surface, config, renderer, overlay });
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(gpu) = &mut self.gpu else { return };
        match event {
            WindowEvent::CloseRequested => {
                self.shared.running.store(false, Ordering::SeqCst);
                // Give the network thread a moment to save remembered chunks.
                std::thread::sleep(Duration::from_millis(300));
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                gpu.config.width = size.width.max(1);
                gpu.config.height = size.height.max(1);
                gpu.surface.configure(gpu.renderer.device(), &gpu.config);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x as f32, position.y as f32);
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => {
                if self.dead {
                    self.act(Action::Respawn);
                } else if self.menu_open {
                    if let Some(slot) = self.hovered {
                        let shift = self.keys.contains(&KeyCode::ShiftLeft) || self.keys.contains(&KeyCode::ShiftRight);
                        self.act(Action::Click { slot, right: button == MouseButton::Right, shift });
                    }
                } else if !self.grabbed {
                    self.grab(true);
                } else if self.typing.is_none() {
                    // Left breaks, right uses or places; the next tick acts.
                    let mut c = self.shared.controls.lock().unwrap();
                    match button {
                        MouseButton::Left => {
                            self.mouse.0 = true;
                            c.buttons.attack = true;
                            c.buttons.attack_presses = c.buttons.attack_presses.saturating_add(1);
                        }
                        MouseButton::Right => {
                            self.mouse.1 = true;
                            c.buttons.use_held = true;
                            c.buttons.use_presses = c.buttons.use_presses.saturating_add(1);
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::MouseInput { state: ElementState::Released, button, .. } => {
                match button {
                    MouseButton::Left => self.mouse.0 = false,
                    MouseButton::Right => self.mouse.1 = false,
                    _ => {}
                }
                self.push_controls();
            }
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.mouse = (false, false);
                self.push_controls();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                let pressed = event.state == ElementState::Pressed;
                // Typing a command.
                if let Some(text) = &mut self.typing {
                    if pressed {
                        match code {
                            KeyCode::Escape => self.typing = None,
                            KeyCode::Enter | KeyCode::NumpadEnter => {
                                let line = self.typing.take().unwrap_or_default();
                                if line.starts_with('/') {
                                    self.act(Action::Command(line));
                                } else if !line.trim().is_empty() {
                                    println!("only commands (starting with /) can be sent so far");
                                }
                            }
                            KeyCode::Backspace => {
                                text.pop();
                            }
                            _ => {
                                if let Some(t) = &event.text {
                                    text.extend(t.chars().filter(|c| !c.is_control()));
                                }
                            }
                        }
                    }
                    self.push_controls();
                    return;
                }
                if pressed {
                    match code {
                        KeyCode::Escape if self.menu_open => self.act(Action::CloseMenu),
                        KeyCode::Escape => self.grab(false),
                        KeyCode::KeyT | KeyCode::Slash if !self.menu_open => {
                            self.typing = Some(if code == KeyCode::Slash { "/".into() } else { String::new() });
                            self.keys.clear();
                        }
                        KeyCode::Digit1
                        | KeyCode::Digit2
                        | KeyCode::Digit3
                        | KeyCode::Digit4
                        | KeyCode::Digit5
                        | KeyCode::Digit6
                        | KeyCode::Digit7
                        | KeyCode::Digit8
                        | KeyCode::Digit9 => {
                            let i = [
                                KeyCode::Digit1,
                                KeyCode::Digit2,
                                KeyCode::Digit3,
                                KeyCode::Digit4,
                                KeyCode::Digit5,
                                KeyCode::Digit6,
                                KeyCode::Digit7,
                                KeyCode::Digit8,
                                KeyCode::Digit9,
                            ]
                            .iter()
                            .position(|&k| k == code)
                            .unwrap_or(0);
                            self.act(Action::Select(i as u8));
                        }
                        _ => {}
                    }
                    if self.typing.is_none() {
                        self.keys.insert(code);
                    }
                } else {
                    self.keys.remove(&code);
                }
                self.push_controls();
            }
            WindowEvent::RedrawRequested => self.frame(),
            _ => {}
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: winit::event::DeviceId, event: DeviceEvent) {
        if let (DeviceEvent::MouseMotion { delta }, true) = (event, self.grabbed) {
            // Vanilla's default sensitivity: 0.15 degrees per count.
            self.yaw += delta.0 as f32 * 0.15;
            self.pitch = (self.pitch + delta.1 as f32 * 0.15).clamp(-90.0, 90.0);
            self.push_controls();
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        if let Some(gpu) = &self.gpu {
            gpu.window.request_redraw();
        }
    }
}
