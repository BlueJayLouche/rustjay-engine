use std::time::{Duration, Instant};

use rustjay_spatial::probe::ProbeProfile;

#[derive(Clone, Copy)]
struct FrameSample {
    fps: f32,
    frame_ms: f32,
    bevy_ms: f32,
    probe_ms: f32,
}

pub struct Profile {
    started: Instant,
    next_report: Instant,
    warmup: u32,
    samples: Vec<FrameSample>,
}

impl Profile {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            next_report: now + Duration::from_secs(5),
            warmup: 0,
            samples: Vec::new(),
        }
    }

    pub fn record(
        &mut self,
        fps: f32,
        frame_ms: f32,
        bevy_ms: f32,
        probe_ms: f32,
        probe: ProbeProfile,
    ) {
        self.warmup += 1;
        if self.warmup > 120 {
            self.samples.push(FrameSample {
                fps,
                frame_ms,
                bevy_ms,
                probe_ms,
            });
            if self.samples.len() > 600 {
                self.samples.remove(0);
            }
        }
        if Instant::now() >= self.next_report && !self.samples.is_empty() {
            self.report(probe);
            self.next_report = Instant::now() + Duration::from_secs(5);
        }
    }

    fn report(&self, probe: ProbeProfile) {
        let fps = percentiles(self.samples.iter().map(|sample| sample.fps));
        let frame = percentiles(self.samples.iter().map(|sample| sample.frame_ms));
        let bevy = percentiles(self.samples.iter().map(|sample| sample.bevy_ms));
        let spatial = percentiles(self.samples.iter().map(|sample| sample.probe_ms));
        log::info!(
            "Profile p50/p95/p99: fps {:?}; frame ms {:?}; Bevy update ms {:?}; probe update ms {:?}",
            fps,
            frame,
            bevy,
            spatial
        );
        log::info!(
            "Probe totals: {} evaluations, {} skipped, {} DMX frames; last evaluate {:.3} ms, last pack {:.3} ms, readback age {:?} ms, {} pending; {} prepare calls in {:.1}s",
            probe.evaluations,
            probe.skipped_evaluations,
            probe.packed_frames,
            probe.evaluate_ms,
            probe.pack_ms,
            probe.readback_age_ms,
            probe.pending_readbacks,
            self.warmup,
            self.started.elapsed().as_secs_f32()
        );
    }
}

fn percentiles(values: impl Iterator<Item = f32>) -> [f32; 3] {
    let mut values: Vec<f32> = values.filter(|value| value.is_finite()).collect();
    values.sort_by(f32::total_cmp);
    [0.50, 0.95, 0.99].map(|quantile| {
        let index = ((values.len() - 1) as f32 * quantile).round() as usize;
        (values[index] * 1000.0).round() / 1000.0
    })
}

#[cfg(test)]
mod tests {
    use super::percentiles;

    #[test]
    fn percentile_summary_is_ordered() {
        assert_eq!(
            percentiles([5.0, 1.0, 4.0, 2.0, 3.0].into_iter()),
            [3.0, 5.0, 5.0]
        );
    }
}
