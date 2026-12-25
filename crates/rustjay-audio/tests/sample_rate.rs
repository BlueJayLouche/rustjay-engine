//! The analysis at every sample rate: frames at exactly 100 a second, and
//! one Kick onset a kick.
use rustjay_audio::analysis::{Analysis, FPS, Source};

/// The tracker counts time in frames, so they come at exactly 100 a second
/// at any rate. Rounding the hop to whole samples made 22.05 and 11.025 kHz
/// read tempos ±0.23% off (#380).
#[test]
fn frames_come_at_100_a_second_at_any_rate() {
    for rate in [
        8_000, 11_025, 22_050, 32_000, 44_100, 48_000, 96_000, 192_000,
    ] {
        let mut a = Analysis::new(rate as f32);
        // In uneven blocks, as a callback might deliver them.
        let frames: usize = vec![0.0f32; rate * 60]
            .chunks(rate / 7 + 13)
            .map(|b| a.push(b))
            .sum();
        assert_eq!(frames, 6_000, "{rate} Hz: {frames} frames in 60 s");
    }
}

/// A kick that decays to silence gives one onset, on the kick, at every
/// common rate: the frame is 21–32 ms at each, where a fixed 1024 samples was
/// 5 ms at 192 kHz and fired through the kick's tail (#363). A kick cut off
/// mid-tone still double-fires on some pitches at any rate (#339).
#[test]
fn kick_onsets_dont_depend_on_the_sample_rate() {
    for rate in [
        8_000.0, 16_000.0, 22_050.0, 32_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0,
        192_000.0,
    ] {
        let (period, kicks) = (60.0 / 128.0, 96);
        let mut samples = vec![0.0f32; ((kicks as f32 * period + 1.0) * rate) as usize];
        for k in 0..kicks {
            let at = (k as f32 * period * rate) as usize;
            let mut ph = 0.0f32;
            for i in 0..(0.6 * rate) as usize {
                let tt = i as f32 / rate;
                ph += std::f32::consts::TAU * (45.0 + 75.0 * (-tt / 0.03).exp()) / rate;
                samples[at + i] += 0.8 * ph.sin() * (-tt / 0.08).exp();
            }
        }
        let mut analysis = Analysis::new(rate);
        let (mut last, mut off) = (0, 0);
        for block in samples.chunks((rate / FPS) as usize) {
            analysis.push(block);
            let s = analysis.snapshot();
            let n = s.sources[Source::Kick as usize].onsets;
            if n != last {
                last = n;
                // Within 40 ms after a kick, the frame's own latency included.
                // Frames come at exactly `FPS` a second at any rate (#380).
                let t = s.frame as f32 / FPS;
                if (t + 0.01) % period > 0.05 {
                    off += 1;
                }
            }
        }
        assert!(
            last.abs_diff(kicks) <= 2 && off <= 2,
            "{rate} Hz: {last} kick onsets for {kicks} kicks, {off} off a kick"
        );
    }
}
