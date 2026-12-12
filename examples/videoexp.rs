//! Measurement tool for video matching: prints, per video, the duration and
//! the 10 frame hashes (4 turns each) as one JSON line.
//! `videoexp key|exact|index FILE...` (index: the frames mltlint takes); MLTLINT_FFMPEG/MLTLINT_FFPROBE pick the tools.
use mltlint::video::{
    duration_us, frame_at, frame_index, frame_k, frame_time_us, frame_times, rotations, FRAMES,
};
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args[1].clone();
    let exact = mode != "key";
    let files = &args[2..];
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if k >= files.len() {
                    break;
                }
                let f = &files[k];
                let t0 = std::time::Instant::now();
                let dur = match duration_us(Path::new(f)) {
                    Ok(d) => d,
                    Err(e) => {
                        eprintln!("{f}: {e}");
                        continue;
                    }
                };
                let times = if mode == "index" { frame_times(Path::new(f)).unwrap_or_default() } else { Default::default() };
                let mut hs: Vec<[u64; 4]> = Vec::new();
                let mut wh = (0, 0);
                let mut err = 0;
                for i in 0..FRAMES {
                    let got = if mode == "index" {
                        frame_k(Path::new(f), &times, frame_index(times.pts_us.len(), i))
                    } else {
                        frame_at(Path::new(f), frame_time_us(dur, i), exact)
                    };
                    match got {
                        Ok(img) => {
                            wh = (img.bounds().dx(), img.bounds().dy());
                            hs.push(rotations(&img));
                        }
                        Err(_) => {
                            err += 1;
                            hs.push([0; 4])
                        }
                    }
                }
                let ms = t0.elapsed().as_millis();
                let _g = out.lock().unwrap();
                println!(
                    "{{\"file\":{:?},\"n\":{},\"dur_us\":{},\"w\":{},\"ht\":{},\"ms\":{},\"err\":{},\"h\":{:?}}}",
                    f, times.pts_us.len(), dur, wh.0, wh.1, ms, err, hs
                );
            });
        }
    });
}
