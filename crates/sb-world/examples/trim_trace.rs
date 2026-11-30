//! Keep only the packets that change blocks (chunk loads and unloads, block
//! updates), e.g. to ship a small demo world.
//!
//!     cargo run -p sb-world --example trim_trace -- <in> <out>
use sb_world::{horizon_protocol::packets::play::Clientbound, trace::Trace};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut t = Trace::read(&mut std::io::BufReader::new(std::fs::File::open(&args[1])?))?;
    let before = t.packets.len();
    t.packets.retain(|p| {
        matches!(
            Clientbound::decode(p.id, &p.payload),
            Ok(Clientbound::LevelChunkWithLight(_)
                | Clientbound::ForgetLevelChunk(_)
                | Clientbound::BlockUpdate(_)
                | Clientbound::SectionBlocksUpdate(_))
        )
    });
    t.write(&mut std::io::BufWriter::new(std::fs::File::create(&args[2])?))?;
    println!("kept {} of {before} packets", t.packets.len());
    Ok(())
}
