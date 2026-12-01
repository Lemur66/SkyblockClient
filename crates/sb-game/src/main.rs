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

use glam::{DVec3, IVec3};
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
}

struct Shared {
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
    let mut c = Connection::connect(&host, port, Duration::from_secs(10))?;
    c.reader.set_read_timeout(Some(Duration::from_secs(30)))?;
    let name = login(&mut c, &host, port, &who)?;
    println!("logged in as {name}");
    let registries = configure(&mut c, view_distance)?;
    println!("joined; opening the window");

    let shared = Arc::new(Shared {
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
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn network(
    mut c: Connection,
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
    c.reader.set_read_timeout(Some(Duration::from_millis(2)))?;
    let mut mesher = Mesher::default();
    let mut next_tick = Instant::now() + TICK;
    let mut level = 0;
    let mut seq: u64 = 0;
    let mut teleports = 0;
    while shared.running.load(Ordering::SeqCst) {
        match c.recv() {
            Ok((id, payload)) => session.handle(&mut c, id, &payload)?,
            Err(e) if e.is_timed_out() => {}
            Err(e) => return Err(e.into()),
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
            let keys = {
                let ctl = shared.controls.lock().unwrap();
                if let Some(p) = &mut session.player
                    && shared.view.lock().unwrap().look.is_none()
                {
                    p.yaw = ctl.yaw;
                    p.pitch = ctl.pitch.clamp(-90.0, 90.0);
                }
                ctl.keys
            };
            let before = session.player.as_ref().map(|p| [p.position.x, p.position.y, p.position.z]);
            session.tick(&mut c, keys)?;
            if let (Some(p), Some(before)) = (&session.player, before) {
                let mut v = shared.view.lock().unwrap();
                v.previous = before;
                v.current = [p.position.x, p.position.y, p.position.z];
                v.eye = p.eye_height();
                v.tick_at = Some(Instant::now());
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

    fn push_controls(&self) {
        let mut c = self.shared.controls.lock().unwrap();
        c.keys = if self.grabbed { self.keys() } else { Keys::default() };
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
        let boxes: Vec<sb_render::EntityBox> = view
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
                })
            })
            .collect();
        let mut enc = gpu.renderer.device().create_command_encoder(&Default::default());
        self.stats = gpu.renderer.render_with(&mut enc, &target, gpu.config.width, gpu.config.height, &camera, &boxes);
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
        let renderer = Renderer::new(device, queue, format, &self.colors, &self.flags);
        println!("click the window to play (Esc releases the mouse). WASD, Space jump, Shift sneak, Ctrl sprint.");
        self.gpu = Some(Gpu { window, surface, config, renderer });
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
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } if !self.grabbed => {
                let grabbed = gpu
                    .window
                    .set_cursor_grab(CursorGrabMode::Locked)
                    .or_else(|_| gpu.window.set_cursor_grab(CursorGrabMode::Confined));
                if grabbed.is_ok() {
                    gpu.window.set_cursor_visible(false);
                    self.grabbed = true;
                    self.push_controls();
                }
            }
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.push_controls();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                if event.state == ElementState::Pressed {
                    if code == KeyCode::Escape {
                        let _ = gpu.window.set_cursor_grab(CursorGrabMode::None);
                        gpu.window.set_cursor_visible(true);
                        self.grabbed = false;
                    }
                    self.keys.insert(code);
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
