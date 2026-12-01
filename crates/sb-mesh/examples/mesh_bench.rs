//! Mesh every section of a recorded session and report the speed.
//!
//!     cargo run --profile fast -p sb-mesh --example mesh_bench -- <blocks.json> <trace> [threads]
use sb_mesh::{Mesher, SectionMesh, Shapes};
use sb_world::{BlockTable, trace::Trace, world::SectionKey};
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let table = BlockTable::from_blocks_json(&std::fs::read(args.get(1).ok_or("blocks.json")?)?)?;
    let trace = Trace::read(&mut std::io::BufReader::new(std::fs::File::open(
        args.get(2).ok_or("trace")?,
    )?))?;
    let threads: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(8);
    let t = Instant::now();
    let (world, errors) = trace.replay()?;
    println!(
        "replayed {} packets in {:.0} ms ({errors} decode errors): {} columns",
        trace.packets.len(),
        t.elapsed().as_secs_f64() * 1e3,
        world.column_count()
    );
    let shapes = Shapes::new(&table);
    let keys: Vec<SectionKey> = world
        .columns()
        .flat_map(|((x, z), c)| (0..c.sections.len() as i32).map(move |sy| SectionKey { x, sy, z }))
        .collect();

    // One thread, several passes; report the best.
    let mut best = f64::MAX;
    let mut mesh = SectionMesh::default();
    for _ in 0..5 {
        mesh.clear();
        let mut m = Mesher::default();
        let t = Instant::now();
        for &k in &keys {
            m.gather(&world, k);
            m.mesh(&shapes, &mut mesh);
        }
        best = best.min(t.elapsed().as_secs_f64());
    }
    let quads: Vec<_> = mesh.quads.iter().chain(&mesh.clear).copied().collect();
    let faces: usize = quads.iter().map(|q| q.area()).sum();
    println!(
        "1 thread: {} sections in {:.1} ms = {:.1} us/section",
        keys.len(),
        best * 1e3,
        best * 1e6 / keys.len() as f64
    );
    println!(
        "{} quads ({} KiB) for {faces} visible faces: greedy merging cut quads {:.1}x",
        quads.len(),
        quads.len() * 8 / 1024,
        faces as f64 / quads.len() as f64
    );

    // All threads.
    let mut best = f64::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        let total: usize = std::thread::scope(|s| {
            keys.chunks(keys.len().div_ceil(threads))
                .map(|part| {
                    let (world, shapes) = (&world, &shapes);
                    s.spawn(move || {
                        let mut m = Mesher::default();
                        let mut out = SectionMesh::default();
                        for &k in part {
                            m.gather(world, k);
                            m.mesh(shapes, &mut out);
                        }
                        out.quads.len() + out.clear.len()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .sum()
        });
        assert_eq!(total, quads.len());
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!("{threads} threads: {:.1} ms for the whole area", best * 1e3);
    Ok(())
}
