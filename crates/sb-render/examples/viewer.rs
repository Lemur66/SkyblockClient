//! Fly around a recorded session's world, with the frame rate in the title.
//!
//!     cargo run --profile fast -p sb-render --example viewer -- <blocks.json> <trace>
//!
//! Without arguments it reads blocks.json and world.sbtrace next to itself.
//!
//! Click to capture the mouse, Esc to release it. WASD to move, Space up,
//! Shift down, Ctrl faster. V toggles vsync. The title bar shows FPS, frame
//! time and what was drawn.
use glam::{DVec3, IVec3};
use sb_mesh::Shapes;
use sb_render::{Camera, FrameStats, Renderer, palette, wanted_features, wanted_limits};
use sb_world::{BlockTable, trace::Trace};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::{CursorGrabMode, Window, WindowId},
};

struct Scene {
    colors: Vec<u32>,
    flags: Vec<u32>,
    meshes: Vec<(sb_world::world::SectionKey, IVec3, sb_mesh::SectionMesh)>,
    start: DVec3,
}

struct Gpu {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    immediate: Option<wgpu::PresentMode>,
}

struct App {
    scene: Option<Scene>,
    gpu: Option<Gpu>,
    camera: Camera,
    keys: HashSet<KeyCode>,
    grabbed: bool,
    vsync: bool,
    last: Instant,
    frames: u32,
    frame_time: Duration,
    worst: Duration,
    window_start: Instant,
    stats: FrameStats,
}

fn load(blocks: &str, trace: &str) -> Result<Scene, Box<dyn std::error::Error>> {
    let table = BlockTable::from_blocks_json(&std::fs::read(blocks)?)?;
    let trace = Trace::read(&mut std::io::BufReader::new(std::fs::File::open(trace)?))?;
    let t = Instant::now();
    let (world, _) = trace.replay()?;
    // Vanilla's shapes when block_facts.json sits next to blocks.json.
    let facts_path = std::path::Path::new(blocks).with_file_name("block_facts.json");
    let shapes = match std::fs::read(&facts_path) {
        Ok(bytes) => {
            let facts = sb_physics::BlockFacts::from_json(&bytes, &table)?;
            Shapes::from_facts(&table, &facts.boxes, |s| {
                let f = facts.get(s);
                (f.flags, f.outline as usize)
            })
        }
        Err(_) => Shapes::new(&table),
    };
    let meshes = sb_mesh::mesh_all(&world, &shapes, std::thread::available_parallelism()?.get());
    println!(
        "loaded {} columns, meshed {} sections in {:.0} ms",
        world.column_count(),
        meshes.len(),
        t.elapsed().as_secs_f64() * 1e3
    );
    // Start above the middle of the loaded area.
    let n = world.column_count().max(1) as i64;
    let (sx, sz) = world.columns().fold((0i64, 0i64), |(a, b), ((x, z), _)| (a + i64::from(x), b + i64::from(z)));
    let start = DVec3::new((sx / n * 16) as f64, 100.0, (sz / n * 16) as f64);
    let meshes = meshes
        .into_iter()
        .map(|(k, q)| (k, IVec3::new(k.x * 16, world.min_y + k.sy * 16, k.z * 16), q))
        .collect();
    Ok(Scene { colors: palette::colors(&table), flags: sb_render::block_flags(&table), meshes, start })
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
                        .with_title("SkyblockClient viewer")
                        .with_inner_size(winit::dpi::PhysicalSize::new(1600, 900)),
                )
                .expect("window"),
        );
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(
            Box::new(event_loop.owned_display_handle()),
        ));
        let surface = instance.create_surface(window.clone()).expect("surface");
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .expect("no GPU adapter");
        let info = adapter.get_info();
        println!("GPU: {} ({:?}, driver {})", info.name, info.backend, info.driver_info);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: None,
            required_features: wanted_features(&adapter),
            required_limits: wanted_limits(&adapter),
            ..Default::default()
        }))
        .expect("device");
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
        // Uncapped frame rate when the platform allows it.
        let immediate = [wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox]
            .into_iter()
            .find(|m| caps.present_modes.contains(m));
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: immediate.unwrap_or(wgpu::PresentMode::Fifo),
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: Default::default(),
        };
        surface.configure(&device, &config);
        let scene = self.scene.take().expect("scene");
        let mut renderer = Renderer::new(device, queue, format, &scene.colors, &scene.flags);
        for (key, origin, mesh) in &scene.meshes {
            renderer.set_section(*key, *origin, mesh);
        }
        println!(
            "uploaded {} quads ({} MiB); one draw call per frame: {}; present mode {:?}",
            renderer.quads_stored(),
            renderer.quads_stored() as usize * 8 >> 20,
            renderer.uses_multi_draw(),
            config.present_mode
        );
        self.camera.pos = scene.start;
        self.gpu = Some(Gpu { window, surface, config, renderer, immediate });
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(gpu) = &mut self.gpu else { return };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                gpu.config.width = size.width.max(1);
                gpu.config.height = size.height.max(1);
                gpu.surface.configure(gpu.renderer.device(), &gpu.config);
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let grabbed = gpu
                    .window
                    .set_cursor_grab(CursorGrabMode::Locked)
                    .or_else(|_| gpu.window.set_cursor_grab(CursorGrabMode::Confined));
                if grabbed.is_ok() {
                    gpu.window.set_cursor_visible(false);
                    self.grabbed = true;
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                if event.state == ElementState::Pressed {
                    match code {
                        KeyCode::Escape => {
                            let _ = gpu.window.set_cursor_grab(CursorGrabMode::None);
                            gpu.window.set_cursor_visible(true);
                            self.grabbed = false;
                        }
                        KeyCode::KeyV if !event.repeat => {
                            self.vsync = !self.vsync;
                            gpu.config.present_mode = if self.vsync {
                                wgpu::PresentMode::Fifo
                            } else {
                                gpu.immediate.unwrap_or(wgpu::PresentMode::Fifo)
                            };
                            gpu.surface.configure(gpu.renderer.device(), &gpu.config);
                        }
                        _ => {}
                    }
                    self.keys.insert(code);
                } else {
                    self.keys.remove(&code);
                }
            }
            WindowEvent::RedrawRequested => self.frame(),
            _ => {}
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: winit::event::DeviceId, event: DeviceEvent) {
        if let (DeviceEvent::MouseMotion { delta }, true) = (event, self.grabbed) {
            let sensitivity = 0.0025;
            self.camera.yaw += delta.0 as f32 * sensitivity;
            self.camera.pitch = (self.camera.pitch + delta.1 as f32 * sensitivity).clamp(-1.55, 1.55);
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        if let Some(gpu) = &self.gpu {
            gpu.window.request_redraw();
        }
    }
}

impl App {
    fn frame(&mut self) {
        let now = Instant::now();
        let dt = now - self.last;
        self.last = now;
        self.fly(dt.as_secs_f64());
        let Some(gpu) = &mut self.gpu else { return };
        let texture = match gpu.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                gpu.surface.configure(gpu.renderer.device(), &gpu.config);
                return;
            }
            _ => return,
        };
        let view = texture.texture.create_view(&Default::default());
        self.camera.aspect = gpu.config.width as f32 / gpu.config.height as f32;
        let mut enc = gpu.renderer.device().create_command_encoder(&Default::default());
        self.stats = gpu.renderer.render(&mut enc, &view, gpu.config.width, gpu.config.height, &self.camera);
        gpu.renderer.queue().submit([enc.finish()]);
        gpu.window.pre_present_notify();
        gpu.renderer.queue().present(texture);

        self.frames += 1;
        self.frame_time += dt;
        self.worst = self.worst.max(dt);
        if self.window_start.elapsed() >= Duration::from_secs(1) {
            let fps = f64::from(self.frames) / self.window_start.elapsed().as_secs_f64();
            let avg = self.frame_time.as_secs_f64() * 1e3 / f64::from(self.frames.max(1));
            let s = self.stats;
            gpu.window.set_title(&format!(
                "SkyblockClient viewer | {fps:.0} FPS | avg {avg:.2} ms, worst {:.2} ms | {}/{} sections, {} quads, {} draws{}",
                self.worst.as_secs_f64() * 1e3,
                s.sections_visible,
                s.sections,
                s.quads,
                s.draws,
                if self.vsync { " | vsync" } else { "" }
            ));
            self.frames = 0;
            self.frame_time = Duration::ZERO;
            self.worst = Duration::ZERO;
            self.window_start = Instant::now();
        }
    }

    fn fly(&mut self, dt: f64) {
        let held = |k| self.keys.contains(&k);
        let speed = if held(KeyCode::ControlLeft) { 60.0 } else { 15.0 } * dt;
        let (sy, cy) = (f64::from(self.camera.yaw).sin(), f64::from(self.camera.yaw).cos());
        let forward = DVec3::new(-sy, 0.0, cy);
        let right = DVec3::new(-cy, 0.0, -sy);
        let mut d = DVec3::ZERO;
        if held(KeyCode::KeyW) { d += forward; }
        if held(KeyCode::KeyS) { d -= forward; }
        if held(KeyCode::KeyD) { d += right; }
        if held(KeyCode::KeyA) { d -= right; }
        if held(KeyCode::Space) { d.y += 1.0; }
        if held(KeyCode::ShiftLeft) { d.y -= 1.0; }
        if d != DVec3::ZERO {
            self.camera.pos += d.normalize() * speed;
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        // Keep a double-clicked console window open long enough to read it.
        eprintln!("press Enter to close");
        let _ = std::io::stdin().read_line(&mut String::new());
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    // Without arguments, use blocks.json and world.sbtrace next to the program.
    let (blocks, trace) = if args.len() >= 3 {
        (args[1].clone(), args[2].clone())
    } else {
        let dir = std::env::current_exe()?.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let at = |f: &str| dir.join(f).to_string_lossy().into_owned();
        (at("blocks.json"), at("world.sbtrace"))
    };
    println!("SkyblockClient viewer");
    println!("  click the window to capture the mouse, Esc to release it");
    println!("  WASD move, Space up, Shift down, hold Ctrl to go faster, V toggles vsync");
    println!("  frame rate and frame times are shown in the title bar");
    let scene = load(&blocks, &trace).map_err(|e| format!("loading {blocks} and {trace}: {e}"))?;
    let event_loop = EventLoop::new()?;
    let mut app = App {
        scene: Some(scene),
        gpu: None,
        camera: Camera {
            pos: DVec3::ZERO,
            yaw: 0.0,
            pitch: 0.3,
            fov_y: 70f32.to_radians(),
            aspect: 16.0 / 9.0,
            fog: 15.5 * 16.0,
        },
        keys: HashSet::new(),
        grabbed: false,
        vsync: false,
        last: Instant::now(),
        frames: 0,
        frame_time: Duration::ZERO,
        worst: Duration::ZERO,
        window_start: Instant::now(),
        stats: FrameStats::default(),
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}
