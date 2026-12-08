//! Diagnostic: encode calm and noisy pictures in turn (worst case for a hardware
//! encoder) and count the errors.
//!   cargo run --example qsv_stress -- [codec] [width] [height] [fps] [kbps] [frames]
//! On Windows, put the FFmpeg DLLs' folder in PATH and MOON_FFMPEG_DIR.

use moon_media::ffenc::{EncoderOptions, FfmpegEncoder};
use moon_media::frame::I420Frame;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let arg = |i: usize, d: &str| a.get(i).cloned().unwrap_or_else(|| d.to_string());
    let codec = arg(1, "hevc_qsv");
    let (w, h): (usize, usize) = (arg(2, "1600").parse()?, arg(3, "900").parse()?);
    let fps: u32 = arg(4, "60").parse()?;
    let kbps: u32 = arg(5, "33000").parse()?;
    let frames: usize = arg(6, "600").parse()?;
    let open = || FfmpegEncoder::with_options(&codec, w, h, fps, kbps, &EncoderOptions { max_refs: 1, ..Default::default() });
    let mut enc = open()?;
    let mut f = I420Frame::new(w, h);
    let mut seed = 0x1234_5678u32;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 24) as u8
    };
    let (mut errors, mut biggest, mut total) = (0usize, 0usize, 0usize);
    let t = std::time::Instant::now();
    for i in 0..frames {
        // 5 calm pictures (moving gradient), then 5 of pure noise.
        let noisy = i % 10 >= 5;
        for (k, p) in f.y.iter_mut().enumerate() {
            *p = if noisy { rnd() } else { ((k % w + i * 7) % 220 + 16) as u8 };
        }
        for p in f.u.iter_mut().chain(f.v.iter_mut()) {
            *p = if noisy { rnd() } else { 128 };
        }
        match enc.encode(&f, i as i64 * 90_000 / fps as i64) {
            Ok(e) => {
                biggest = biggest.max(e.data.len());
                total += e.data.len();
            }
            Err(e) => {
                errors += 1;
                eprintln!("frame {i} ({}): {e:#}", if noisy { "noise" } else { "calm" });
                enc = open()?;
            }
        }
    }
    let per_frame_budget = kbps as usize * 1000 / 8 / fps as usize;
    println!(
        "{codec} {w}x{h}@{fps} {kbps} kbps: {frames} pictures, {errors} errors, biggest {} KB ({:.1}x a frame's budget), avg {} KB, {:.1} s",
        biggest / 1000,
        biggest as f64 / per_frame_budget as f64,
        total / frames.max(1) / 1000,
        t.elapsed().as_secs_f64()
    );
    Ok(())
}
