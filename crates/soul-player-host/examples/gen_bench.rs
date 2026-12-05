//! Quick timing of the generated-cover render at each tier size. Run release:
//!   cargo run --release -p soul-player-host --example gen_bench
use std::time::Instant;

fn main() {
    let seeds: [u64; 8] = [
        1,
        0x9e37_79b9,
        42,
        0xdead_beef,
        7,
        0x1234_5678_9abc,
        99,
        0xfeed_face,
    ];
    for &px in &[32u32, 64, 128, 256, 384, 512, 768, 1024, 1440] {
        // warmup
        for &s in &seeds {
            std::hint::black_box(soul_player_host::generated_cover::render_rgba(s, px));
        }
        let iters = if px <= 256 { 60 } else { 20 };
        let mut ts = Vec::new();
        for i in 0..iters {
            let s = seeds[(i as usize) % seeds.len()];
            let t = Instant::now();
            let v = soul_player_host::generated_cover::render_rgba(s, px);
            ts.push(t.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(v);
        }
        ts.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = ts[ts.len() / 2];
        let max = ts[ts.len() - 1];
        println!(
            "{px:>5}px  median {median:>8.3} ms   max {max:>8.3} ms   ({} px, {:.2} ns/px)",
            px * px,
            median * 1e6 / f64::from(px * px)
        );
    }
}
