//! Render a recorded session's world to a PNG, headless.
//!
//!     cargo run --profile fast -p sb-render --example render_png -- \
//!         <blocks.json> <trace or cache folder> <out.png> [x y z yaw_deg pitch_deg]
//!
//! Without a position the camera starts above the middle of the loaded area.
use glam::{DVec3, IVec3};
use sb_mesh::Shapes;
use sb_render::{Camera, Renderer, palette, wanted_features, wanted_limits};
use sb_world::{BlockTable, trace::Trace};
use std::time::Instant;

const W: u32 = 1600;
const H: u32 = 900;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let table = BlockTable::from_blocks_json(&std::fs::read(&args[1])?)?;
    let out_path = &args[3];
    // A recorded session, or a remembered-chunk cache folder (with meta.json).
    let source = std::path::Path::new(&args[2]);
    let world = if source.join("meta.json").exists() {
        let (store, min_y, height) = sb_world::store::Store::open_existing(source, &table)?;
        let mut world = sb_world::World::new(min_y, height, table.global_bits(), 0);
        let n = store.load_into(&mut world)?;
        println!("loaded {n} remembered columns from {}", source.display());
        world
    } else {
        let trace = Trace::read(&mut std::io::BufReader::new(std::fs::File::open(source)?))?;
        trace.replay()?.0
    };
    // With block_facts.json (env FACTS), shapes come from vanilla's outlines.
    let facts_json = std::env::var("FACTS").ok().map(std::fs::read).transpose()?;
    let shapes = match &facts_json {
        Some(bytes) => {
            let facts = sb_physics::BlockFacts::from_json(bytes, &table)?;
            Shapes::from_facts(&table, &facts.boxes, |s| {
                let f = facts.get(s);
                (f.flags, f.outline as usize)
            })
        }
        None => Shapes::new(&table),
    };
    let t = Instant::now();
    let meshes = sb_mesh::mesh_all(&world, &shapes, std::thread::available_parallelism()?.get());
    println!("meshed {} sections in {:.0} ms", meshes.len(), t.elapsed().as_secs_f64() * 1e3);

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        ..Default::default()
    }))?;
    println!("adapter: {} ({:?})", adapter.get_info().name, adapter.get_info().backend);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: None,
        required_features: wanted_features(&adapter),
        required_limits: wanted_limits(&adapter),
        ..Default::default()
    }))?;
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut r = Renderer::new(device.clone(), queue.clone(), format, &palette::colors(&table), &sb_render::block_flags(&table));
    for (key, mesh) in &meshes {
        let origin = IVec3::new(key.x * 16, world.min_y + key.sy * 16, key.z * 16);
        r.set_section(*key, origin, mesh);
    }
    println!("uploaded {} quads; multi-draw: {}", r.quads_stored(), r.uses_multi_draw());

    // Camera: from the arguments, or above the middle of the loaded area.
    let camera_pos = if args.len() >= 9 {
        let f = |i: usize| args[i].parse::<f64>().unwrap();
        (DVec3::new(f(4), f(5), f(6)), (f(7) as f32).to_radians(), (f(8) as f32).to_radians())
    } else {
        let (mut sx, mut sz, mut n) = (0i64, 0i64, 0i64);
        for ((x, z), _) in world.columns() {
            sx += i64::from(x);
            sz += i64::from(z);
            n += 1;
        }
        let (cx, cz) = ((sx / n.max(1)) as i32 * 16 + 8, (sz / n.max(1)) as i32 * 16 + 8);
        let mut top = world.min_y;
        for y in (world.min_y..world.min_y + world.section_count as i32 * 16).rev() {
            if world.block(cx, y, cz).is_some_and(|s| !table.is_air(s)) {
                top = y;
                break;
            }
        }
        (DVec3::new(f64::from(cx), f64::from(top + 30), f64::from(cz - 90)), 0.0, 20f32.to_radians())
    };
    let camera = Camera {
        pos: camera_pos.0,
        yaw: camera_pos.1,
        pitch: camera_pos.2,
        fov_y: 70f32.to_radians(),
        aspect: W as f32 / H as f32,
        fog: std::env::var("FOG_CHUNKS").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(12.0) * 16.0,
    };
    println!("camera at {:.0?} yaw {:.0} pitch {:.0}", camera.pos, camera.yaw.to_degrees(), camera.pitch.to_degrees());

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("target"),
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let row = (W * 4).next_multiple_of(256);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(row * H),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&Default::default());
    let stats = r.render(&mut enc, &view, W, H, &camera);
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(H) },
        },
        wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    println!("{stats:?}");
    readback.slice(..).map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
    let data = readback.slice(..).get_mapped_range()?;
    let mut pixels = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        let start = (y * row) as usize;
        pixels.extend_from_slice(&data[start..start + (W * 4) as usize]);
    }
    let file = std::io::BufWriter::new(std::fs::File::create(out_path)?);
    let mut png = png::Encoder::new(file, W, H);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header()?.write_image_data(&pixels)?;
    println!("wrote {out_path}");
    Ok(())
}
