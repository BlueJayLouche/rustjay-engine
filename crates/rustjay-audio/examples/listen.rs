//! Hear the beat tracker on a live input, or on a recording.
//!
//! ```text
//! cargo run -p rustjay-audio --release --example listen -- "BlackHole 2ch" [seconds]
//! cargo run -p rustjay-audio --release --example listen -- --file take.f32 [sample_rate] [--ml]
//! cargo run -p rustjay-audio --release --example listen -- --mel take.f32 sample_rate mel.f32
//! ```
//!
//! Live, it reads the grid at 60 Hz as the engine does, and prints each beat
//! as it's seen. A file is raw mono f32le (`ffmpeg -i x -f f32le -ac 1 -ar
//! 48000 take.f32`); it prints CSV: each beat, and each Kick, Snare, Hats and
//! Bass onset, by time; `--ml` runs the learned activation instead of the
//! DSP's. `--mel` writes each frame's 80 log-mel bands as f32le.

use rustjay_audio::AudioAnalyzer;
use rustjay_audio::analysis::{Activation, Analysis, FPS, Source};
use rustjay_core::AudioState;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--file") if args.len() > 1 => {
            let rate = args[2..].iter().find(|a| *a != "--ml");
            let ml = args[2..].iter().any(|a| a == "--ml");
            file(&args[1], rate.map_or(Ok(48_000.0), |s| s.parse())?, ml)
        }
        Some("--mel") if args.len() == 4 => mel(&args[1], args[2].parse()?, &args[3]),
        Some(device) => live(device, args.get(1).map_or(Ok(60), |s| s.parse())?),
        None => anyhow::bail!(
            "usage: listen <device> [seconds] | --file <take.f32> [rate] [--ml] | --mel <take.f32> <rate> <out.f32>"
        ),
    }
}

fn live(device: &str, seconds: u64) -> anyhow::Result<()> {
    let mut analyzer = AudioAnalyzer::new();
    println!("listening to {}", analyzer.start_with_device(Some(device))?);
    let mut audio = AudioState::default();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(16));
        analyzer.read_grid(&mut audio);
        if audio.beat {
            let levels = audio.source_levels.map(|l| (l * 9.0).round() as u8);
            println!(
                "{:7.3}s beat {:4} {}/4 {:6.2} bpm conf {:.2}{} levels {levels:?} dropped {}",
                start.elapsed().as_secs_f32(),
                audio.beats,
                audio.beat_in_bar + 1,
                audio.bpm,
                audio.tempo_confidence,
                if audio.tempo_locked { " locked" } else { "" },
                analyzer.dropped_samples(),
            );
        }
    }
    Ok(())
}

fn file(path: &str, sample_rate: f32, ml: bool) -> anyhow::Result<()> {
    let bytes = std::fs::read(path)?;
    let (chunks, _) = bytes.as_chunks::<4>();
    let samples: Vec<f32> = chunks.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let mut analysis = Analysis::new(sample_rate);
    if ml {
        analysis.set_activation(Activation::Model);
    }
    let mut last = *analysis.snapshot();
    println!("kind,t,beats,beat_in_bar,bpm,confidence,locked");
    for block in samples.chunks(((sample_rate / FPS) as usize).max(1)) {
        analysis.push(block);
        let s = *analysis.snapshot();
        let t = s.frame as f32 / FPS;
        for (src, name) in [
            (Source::Kick, "kick"),
            (Source::Snare, "snare"),
            (Source::Hats, "hats"),
            (Source::Bass, "bass"),
        ] {
            let i = src as usize;
            if s.sources[i].onsets != last.sources[i].onsets {
                println!("{name},{t:.3},,,,,");
            }
        }
        let g = s.grid;
        if g.beats != last.grid.beats {
            println!(
                "beat,{t:.3},{},{},{:.2},{:.2},{}",
                g.beats, g.beat_in_bar, g.bpm, g.confidence, g.locked
            );
        }
        last = s;
    }
    Ok(())
}

fn mel(path: &str, sample_rate: f32, out: &str) -> anyhow::Result<()> {
    let bytes = std::fs::read(path)?;
    let (chunks, _) = bytes.as_chunks::<4>();
    let samples: Vec<f32> = chunks.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let mut analysis = Analysis::new(sample_rate);
    let mut mel = Vec::new();
    for block in samples.chunks(((sample_rate / FPS).round() as usize).max(1)) {
        if analysis.push(block) > 0 {
            mel.extend(
                analysis
                    .log_mel_frame()
                    .iter()
                    .flat_map(|x| x.to_le_bytes()),
            );
        }
    }
    Ok(std::fs::write(out, mel)?)
}
