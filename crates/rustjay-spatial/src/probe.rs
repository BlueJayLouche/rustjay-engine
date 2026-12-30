use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use wgpu::util::DeviceExt;

use rustjay_lighting::{
    ArtNetTransport, Dest, DmxFrame, DmxSender, SacnTransport, SegmentColor, builtin_profiles,
    color_pipeline, pack_fixtures,
};

pub const PROBES_PER_FIXTURE: usize = 100;
/// Evaluations whose colours can be on their way back from the GPU at once.
///
/// Each readback waits behind whatever the host queued before it, so in a
/// busy host it takes more than a frame. With two slots, KOVVBOJ at ~50 fps
/// skipped four evaluations in five. Still bounded, still newest-wins: more
/// slots only mean the colours sent can be a frame or two older under load.
const READBACK_SLOTS: usize = 4;

/// Where a [`ProbeEngine`] sends what it evaluates, and what it evaluates.
///
/// Nothing is sent by default: putting light on a network is the caller's
/// explicit choice.
#[derive(Debug, Clone, Default)]
pub struct ProbeOptions {
    /// Art-Net destination for the packed frames.
    pub artnet: Option<Dest>,
    /// sACN destination. Every universe goes one up, as sACN has no universe 0.
    pub sacn: Option<Dest>,
    /// Only the projected input, without the radial and noise demonstration
    /// fields over it.
    pub projected_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixturePatch {
    pub name: String,
    pub start_universe: u16,
    pub start_channel: u16,
    pub probe_count: usize,
    /// The controller port the Fixture is wired to, when the model names one
    /// (an `LED_*` node's `port`). A Fixture on another port than the one
    /// before it starts a fresh universe.
    pub port: Option<String>,
}

impl FixturePatch {
    pub fn channel_count(&self) -> usize {
        self.probe_count * 3 + 1
    }
}

#[derive(Clone)]
pub struct GeneratedLayout {
    pub positions: Vec<[f32; 4]>,
    pub fixtures: Vec<FixturePatch>,
}

impl GeneratedLayout {
    pub fn new(fixture_count: usize) -> Self {
        let side = (fixture_count as f32).sqrt().ceil() as usize;
        let bars = (0..fixture_count)
            .map(|fixture| {
                let x = fixture % side;
                let y = fixture / side;
                let x = (x as f32 - (side - 1) as f32 * 0.5) * 0.8;
                let y = (y as f32 - (side - 1) as f32 * 0.5) * 0.8;
                let positions = (0..PROBES_PER_FIXTURE)
                    .map(|probe| {
                        let z = (probe as f32 / (PROBES_PER_FIXTURE - 1) as f32 - 0.5) * 8.0;
                        [x, y, z, 1.0]
                    })
                    .collect();
                (format!("Fixture {fixture}"), positions)
            })
            .collect();
        Self::from_bars(bars).expect("generated fixture layout")
    }

    pub fn from_bars(bars: Vec<(String, Vec<[f32; 4]>)>) -> anyhow::Result<Self> {
        let mut positions = Vec::new();
        let mut fixtures = Vec::with_capacity(bars.len());
        for (name, bar_positions) in bars {
            anyhow::ensure!(!bar_positions.is_empty(), "{name} has no probes");
            let probe_count = bar_positions.len();
            let channel_count = probe_count * 3 + 1;
            anyhow::ensure!(channel_count <= 512, "{name} exceeds one DMX universe");
            anyhow::ensure!(
                bar_positions
                    .iter()
                    .flatten()
                    .all(|value| value.is_finite()),
                "{name} has a non-finite probe position"
            );
            fixtures.push(FixturePatch {
                name,
                start_universe: 0,
                start_channel: 1,
                probe_count,
                port: None,
            });
            positions.extend(bar_positions);
        }
        let mut layout = Self {
            positions,
            fixtures,
        };
        layout.patch_from(0, 1);
        Ok(layout)
    }

    /// Patch the fixtures one after another from `universe` and `channel`
    /// (1–512), never splitting one across universes, and starting a fresh
    /// universe where the port changes.
    pub fn patch_from(&mut self, mut universe: u16, channel: u16) {
        let mut channel = channel.clamp(1, 512) as usize;
        for i in 0..self.fixtures.len() {
            let new_port = i > 0 && self.fixtures[i].port != self.fixtures[i - 1].port;
            let fixture = &mut self.fixtures[i];
            let count = fixture.channel_count();
            if channel + count - 1 > 512 || (new_port && channel != 1) {
                universe = universe.wrapping_add(1);
                channel = 1;
            }
            fixture.start_universe = universe;
            fixture.start_channel = channel as u16;
            channel += count;
            if channel > 512 {
                universe = universe.wrapping_add(1);
                channel = 1;
            }
        }
    }

    pub fn probe_count(&self) -> usize {
        self.positions.len()
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FieldParams {
    time: f32,
    opacity: f32,
    replace: f32,
    additive: f32,
    /// The part of the projected input to sample: `[u0, v0, u1, v1]`.
    crop: [f32; 4],
    /// `x`: how the projected input maps onto the probes. 0, the flat front
    /// projection; 1, through `clip_from_world` (a virtual projector); 2,
    /// dark.
    projector: [f32; 4],
    /// A virtual projector's clip space from world space (wgpu clip, columns).
    clip_from_world: [[f32; 4]; 4],
}

/// The whole input.
pub const FULL_CROP: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

type CompletedReadback = (u64, Option<Instant>, Arc<[[f32; 4]]>);

struct ReadbackSlot {
    buffer: wgpu::Buffer,
    pending: Option<std::sync::mpsc::Receiver<bool>>,
    frame: u64,
    scheduled_at: Option<Instant>,
}

impl ReadbackSlot {
    fn new(device: &wgpu::Device, size: u64) -> Self {
        Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Spatial Probe Readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            pending: None,
            frame: 0,
            scheduled_at: None,
        }
    }
}

pub struct ProbeProfile {
    pub evaluations: u64,
    pub skipped_evaluations: u64,
    pub packed_frames: u64,
    pub evaluate_ms: f32,
    pub pack_ms: f32,
    pub readback_age_ms: Option<f32>,
    pub pending_readbacks: usize,
}

pub struct ProbeEngine {
    pub layout: GeneratedLayout,
    _positions: wgpu::Buffer,
    colors: wgpu::Buffer,
    bind_group_layout: wgpu::BindGroupLayout,
    radial_pipeline: wgpu::ComputePipeline,
    noise_pipeline: wgpu::ComputePipeline,
    projected_pipeline: wgpu::ComputePipeline,
    radial_bind_group: wgpu::BindGroup,
    noise_bind_group: wgpu::BindGroup,
    projected_bind_group: wgpu::BindGroup,
    radial_params: wgpu::Buffer,
    noise_params: wgpu::Buffer,
    projected_params: wgpu::Buffer,
    readback: Vec<ReadbackSlot>,
    next_readback: usize,
    next_evaluation: Instant,
    scheduled_frame: u64,
    completed_frame: u64,
    packed_frame: u64,
    latest_colors: Arc<[[f32; 4]]>,
    latest_readback_at: Option<Instant>,
    last_evaluate_ms: f32,
    last_pack_ms: f32,
    artnet_sender: Option<DmxSender>,
    sacn_sender: Option<DmxSender>,
    projected_only: bool,
    crop: [f32; 4],
    /// Sample through the virtual projectors instead of the flat projection.
    use_projectors: bool,
    /// Each virtual projector's picture bind group and parameters, by index;
    /// `None` while it has no picture.
    projector_sources: Vec<Option<(wgpu::BindGroup, wgpu::Buffer)>>,
    projector_matrices: Vec<[[f32; 4]; 4]>,
    pub evaluations: u64,
    pub skipped_evaluations: u64,
    pub packed_frames: u64,
}

impl ProbeEngine {
    pub fn new(
        device: &wgpu::Device,
        layout: GeneratedLayout,
        source_view: &wgpu::TextureView,
        source_sampler: &wgpu::Sampler,
        options: ProbeOptions,
    ) -> anyhow::Result<Self> {
        let probe_count = layout.probe_count();
        let color_bytes = (probe_count * 16) as u64;
        let positions = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Spatial Probe Positions"),
            contents: bytemuck::cast_slice(&layout.positions),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });
        let colors = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Spatial Probe Linear Colours"),
            size: color_bytes,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let radial_params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Radial Pulse Parameters"),
            contents: bytemuck::bytes_of(&FieldParams {
                time: 0.0,
                opacity: 0.85,
                replace: 1.0,
                additive: 0.0,
                crop: FULL_CROP,
                ..bytemuck::Zeroable::zeroed()
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let noise_params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Noise Field Parameters"),
            contents: bytemuck::bytes_of(&FieldParams {
                time: 0.0,
                opacity: 0.45,
                replace: 0.0,
                additive: 1.0,
                crop: FULL_CROP,
                ..bytemuck::Zeroable::zeroed()
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let projected_params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Projected Volumetric Input Parameters"),
            contents: bytemuck::bytes_of(&FieldParams {
                time: 0.0,
                opacity: 0.35,
                replace: 0.0,
                additive: 0.0,
                crop: FULL_CROP,
                ..bytemuck::Zeroable::zeroed()
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Spatial Probe Bind Group Layout"),
            entries: &[
                storage_entry(0, true),
                storage_entry(1, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Spatial Probe Pipeline Layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            ..Default::default()
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Volumetric Content"),
            source: wgpu::ShaderSource::Wgsl(include_str!("probe.wgsl").into()),
        });
        let radial_pipeline = compute_pipeline(device, &pipeline_layout, &shader, "radial_pulse");
        let noise_pipeline = compute_pipeline(device, &pipeline_layout, &shader, "noise_field");
        let projected_pipeline =
            compute_pipeline(device, &pipeline_layout, &shader, "projected_input");
        let radial_bind_group = bind_group(
            device,
            &bind_group_layout,
            &positions,
            &colors,
            &radial_params,
            source_view,
            source_sampler,
        );
        let noise_bind_group = bind_group(
            device,
            &bind_group_layout,
            &positions,
            &colors,
            &noise_params,
            source_view,
            source_sampler,
        );
        let projected_bind_group = bind_group(
            device,
            &bind_group_layout,
            &positions,
            &colors,
            &projected_params,
            source_view,
            source_sampler,
        );
        let readback = (0..READBACK_SLOTS)
            .map(|_| ReadbackSlot::new(device, color_bytes))
            .collect();
        let (artnet_sender, sacn_sender) = senders(&options)?;
        Ok(Self {
            layout,
            _positions: positions,
            colors,
            bind_group_layout,
            radial_pipeline,
            noise_pipeline,
            projected_pipeline,
            radial_bind_group,
            noise_bind_group,
            projected_bind_group,
            radial_params,
            noise_params,
            projected_params,
            readback,
            next_readback: 0,
            next_evaluation: Instant::now(),
            scheduled_frame: 0,
            completed_frame: 0,
            packed_frame: 0,
            latest_colors: Arc::from(Vec::new()),
            latest_readback_at: None,
            last_evaluate_ms: 0.0,
            last_pack_ms: 0.0,
            artnet_sender,
            sacn_sender,
            projected_only: options.projected_only,
            crop: FULL_CROP,
            use_projectors: false,
            projector_sources: Vec::new(),
            projector_matrices: Vec::new(),
            evaluations: 0,
            skipped_evaluations: 0,
            packed_frames: 0,
        })
    }

    /// Change where frames go and what is evaluated, while running. The new
    /// senders are built first, so a destination that fails leaves the old
    /// ones sending.
    pub fn set_options(&mut self, options: ProbeOptions) -> anyhow::Result<()> {
        let (artnet, sacn) = senders(&options)?;
        // Dropping a sender stops its thread.
        self.artnet_sender = artnet;
        self.sacn_sender = sacn;
        self.projected_only = options.projected_only;
        Ok(())
    }

    /// Sample only `crop` (`[u0, v0, u1, v1]`, 0 to 1 from the top left) of
    /// the projected input, from the next evaluation on.
    pub fn set_crop(&mut self, crop: [f32; 4]) {
        self.crop = crop;
    }

    /// Map the projected input through the virtual projectors (their
    /// pictures, added where beams overlap) instead of the flat projection of
    /// the bound source. Probes outside every lit beam go dark.
    pub fn use_projectors(&mut self, on: bool) {
        self.use_projectors = on;
    }

    /// Virtual projector `index`'s picture, or `None` for dark.
    pub fn set_projector_source(
        &mut self,
        device: &wgpu::Device,
        index: usize,
        source: Option<(&wgpu::TextureView, &wgpu::Sampler)>,
    ) {
        if self.projector_sources.len() <= index {
            self.projector_sources.resize_with(index + 1, || None);
        }
        self.projector_sources[index] = source.map(|(view, sampler)| {
            let params = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Virtual Projector Probe Parameters"),
                size: std::mem::size_of::<FieldParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = bind_group(
                device,
                &self.bind_group_layout,
                &self._positions,
                &self.colors,
                &params,
                view,
                sampler,
            );
            (group, params)
        });
    }

    /// Where virtual projector `index` throws from: its clip space from world
    /// space (wgpu clip, column-major).
    pub fn set_projector_matrix(&mut self, index: usize, clip_from_world: [[f32; 4]; 4]) {
        if self.projector_matrices.len() <= index {
            self.projector_matrices.resize(index + 1, [[0.0; 4]; 4]);
        }
        self.projector_matrices[index] = clip_from_world;
    }

    pub fn set_source(
        &mut self,
        device: &wgpu::Device,
        source_view: &wgpu::TextureView,
        source_sampler: &wgpu::Sampler,
    ) {
        self.radial_bind_group = bind_group(
            device,
            &self.bind_group_layout,
            &self._positions,
            &self.colors,
            &self.radial_params,
            source_view,
            source_sampler,
        );
        self.noise_bind_group = bind_group(
            device,
            &self.bind_group_layout,
            &self._positions,
            &self.colors,
            &self.noise_params,
            source_view,
            source_sampler,
        );
        self.projected_bind_group = bind_group(
            device,
            &self.bind_group_layout,
            &self._positions,
            &self.colors,
            &self.projected_params,
            source_view,
            source_sampler,
        );
    }

    pub fn completed_frame(&self) -> u64 {
        self.completed_frame
    }

    pub fn latest_colors(&self) -> &Arc<[[f32; 4]]> {
        &self.latest_colors
    }

    pub fn profile(&self) -> ProbeProfile {
        ProbeProfile {
            evaluations: self.evaluations,
            skipped_evaluations: self.skipped_evaluations,
            packed_frames: self.packed_frames,
            evaluate_ms: self.last_evaluate_ms,
            pack_ms: self.last_pack_ms,
            readback_age_ms: self
                .latest_readback_at
                .map(|time| time.elapsed().as_secs_f32() * 1000.0),
            pending_readbacks: self
                .readback
                .iter()
                .filter(|slot| slot.pending.is_some())
                .count(),
        }
    }

    pub fn update(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, time: f32) {
        let now = Instant::now();
        if now >= self.next_evaluation {
            let interval = Duration::from_secs_f64(1.0 / 44.0);
            self.next_evaluation = advance_evaluation_deadline(now, self.next_evaluation, interval);
            self.evaluate(device, queue, time);
        }
        self.take_latest(device);
        if self.completed_frame > self.packed_frame && !self.latest_colors.is_empty() {
            let pack_started = Instant::now();
            let frame = build_dmx_frame(&self.layout, &self.latest_colors);
            self.last_pack_ms = pack_started.elapsed().as_secs_f32() * 1000.0;
            if let Some(sender) = &self.artnet_sender {
                sender.submit(frame.clone());
            }
            if let Some(sender) = &self.sacn_sender {
                sender.submit(to_sacn_frame(&frame));
            }
            self.packed_frame = self.completed_frame;
            self.packed_frames += 1;
            if self.packed_frames == 1 || self.packed_frames.is_multiple_of(220) {
                log::info!(
                    "Probe frame {}: {} universes, {} evaluations, {} skipped, first RGBA {:?}",
                    self.packed_frame,
                    frame.len(),
                    self.evaluations,
                    self.skipped_evaluations,
                    self.latest_colors[0]
                );
            }
        }
    }

    fn evaluate(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, time: f32) {
        let slot = self.next_readback;
        if self.readback[slot].pending.is_some() {
            self.skipped_evaluations += 1;
            return;
        }
        let started = Instant::now();
        let projected_only = self.projected_only;
        for (buffer, opacity, replace, additive) in [
            (
                &self.radial_params,
                if projected_only { 0.0 } else { 0.85 },
                1.0,
                0.0,
            ),
            (
                &self.noise_params,
                if projected_only { 0.0 } else { 0.45 },
                0.0,
                1.0,
            ),
            (
                &self.projected_params,
                if projected_only { 1.0 } else { 0.35 },
                if projected_only || self.use_projectors {
                    1.0
                } else {
                    0.0
                },
                0.0,
            ),
        ] {
            // With projectors, the projected pass only clears to dark; each
            // lit projector then adds its picture.
            let dark = self.use_projectors && std::ptr::eq(buffer, &self.projected_params);
            queue.write_buffer(
                buffer,
                0,
                bytemuck::bytes_of(&FieldParams {
                    time,
                    opacity,
                    replace,
                    additive,
                    crop: self.crop,
                    projector: [if dark { 2.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                    ..bytemuck::Zeroable::zeroed()
                }),
            );
        }
        let projectors: Vec<&wgpu::BindGroup> = if self.use_projectors {
            self.projector_sources
                .iter()
                .enumerate()
                .filter_map(|(i, source)| {
                    let (group, params) = source.as_ref()?;
                    let clip_from_world = *self.projector_matrices.get(i)?;
                    queue.write_buffer(
                        params,
                        0,
                        bytemuck::bytes_of(&FieldParams {
                            time,
                            opacity: 1.0,
                            replace: 0.0,
                            additive: 1.0,
                            crop: FULL_CROP,
                            projector: [1.0, 0.0, 0.0, 0.0],
                            clip_from_world,
                        }),
                    );
                    Some(group)
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Volumetric Probe Evaluation"),
        });
        for (pipeline, bind_group) in [
            (&self.radial_pipeline, &self.radial_bind_group),
            (&self.noise_pipeline, &self.noise_bind_group),
            (&self.projected_pipeline, &self.projected_bind_group),
        ]
        .into_iter()
        .chain(
            projectors
                .into_iter()
                .map(|group| (&self.projected_pipeline, group)),
        ) {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Volumetric Content Dispatch"),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.dispatch_workgroups((self.layout.probe_count() as u32).div_ceil(64), 1, 1);
        }
        self.scheduled_frame += 1;
        self.readback[slot].frame = self.scheduled_frame;
        self.readback[slot].scheduled_at = Some(started);
        encoder.copy_buffer_to_buffer(
            &self.colors,
            0,
            &self.readback[slot].buffer,
            0,
            self.colors.size(),
        );
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        self.readback[slot]
            .buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result.is_ok());
            });
        self.readback[slot].pending = Some(rx);
        self.next_readback = (slot + 1) % READBACK_SLOTS;
        self.evaluations += 1;
        self.last_evaluate_ms = started.elapsed().as_secs_f32() * 1000.0;
    }

    fn take_latest(&mut self, device: &wgpu::Device) {
        let _ = device.poll(wgpu::PollType::Poll);
        let mut newest: Option<CompletedReadback> = None;
        for slot in &mut self.readback {
            let Some(receiver) = &slot.pending else {
                continue;
            };
            match receiver.try_recv() {
                Ok(true) => {
                    let bytes = slot.buffer.slice(..).get_mapped_range();
                    if let Ok(bytes) = bytes {
                        let colors: Arc<[[f32; 4]]> =
                            Arc::from(bytemuck::cast_slice::<u8, [f32; 4]>(&bytes).to_vec());
                        if newest
                            .as_ref()
                            .is_none_or(|(frame, ..)| slot.frame > *frame)
                        {
                            newest = Some((slot.frame, slot.scheduled_at, colors));
                        }
                    }
                    slot.buffer.unmap();
                    slot.pending = None;
                }
                Ok(false) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    slot.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        // Never step back to an older frame, should one finish after a newer.
        if let Some((frame, scheduled_at, colors)) = newest
            && frame > self.completed_frame
        {
            self.completed_frame = frame;
            self.latest_readback_at = scheduled_at;
            self.latest_colors = colors;
        }
    }
}

/// One sender per destination the options name, at the probes' 44 Hz.
fn senders(options: &ProbeOptions) -> anyhow::Result<(Option<DmxSender>, Option<DmxSender>)> {
    let artnet = options
        .artnet
        .clone()
        .map(|destination| -> anyhow::Result<DmxSender> {
            let transport = ArtNetTransport::new(destination)?;
            Ok(DmxSender::spawn(Box::new(transport), 44.0))
        })
        .transpose()?;
    let sacn = options
        .sacn
        .clone()
        .map(|destination| -> anyhow::Result<DmxSender> {
            let transport = SacnTransport::new(destination, 100, "spatial")?;
            Ok(DmxSender::spawn(Box::new(transport), 44.0))
        })
        .transpose()?;
    Ok((artnet, sacn))
}

fn advance_evaluation_deadline(now: Instant, next: Instant, interval: Duration) -> Instant {
    let next = next + interval;
    if now > next + interval {
        now + interval
    } else {
        next
    }
}

fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn compute_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    entry_point: &str,
) -> wgpu::ComputePipeline {
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry_point),
        layout: Some(layout),
        module: shader,
        entry_point: Some(entry_point),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

fn bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    positions: &wgpu::Buffer,
    colors: &wgpu::Buffer,
    params: &wgpu::Buffer,
    source_view: &wgpu::TextureView,
    source_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Spatial Probe Bind Group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: positions.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: colors.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: params.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(source_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(source_sampler),
            },
        ],
    })
}

pub fn build_dmx_frame(layout: &GeneratedLayout, colors: &[[f32; 4]]) -> DmxFrame {
    assert_eq!(layout.probe_count(), colors.len());
    let profiles = builtin_profiles();
    let profile = profiles.iter().find(|profile| profile.id == "rgb").unwrap();
    let color = SegmentColor::default();
    let mut frame = DmxFrame::new();
    let mut first = 0;
    for patch in &layout.fixtures {
        let channel_count = patch.channel_count();
        let mut channels = Vec::with_capacity(channel_count);
        for probe in &colors[first..first + patch.probe_count] {
            channels.extend(color_pipeline(display_bgra(*probe), 2.2, &color, profile));
        }
        first += patch.probe_count;
        channels.push(255);
        pack_fixtures(
            &mut frame,
            channel_count,
            &channels,
            patch.start_universe,
            patch.start_channel,
        );
    }
    frame
}

fn to_sacn_frame(frame: &DmxFrame) -> DmxFrame {
    let mut shifted = DmxFrame::new();
    for (universe, data) in frame.iter() {
        shifted.set(universe.saturating_add(1), *data);
    }
    shifted
}

fn linear_to_srgb(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

/// A probe colour (linear) as the BGRA8 display bytes a lighting pipeline
/// takes, such as `rustjay_lighting::color_pipeline`: what a host that patches
/// the rig with its own fixture profiles feeds it, from `latest_colors`.
pub fn display_bgra(color: [f32; 4]) -> [u8; 4] {
    let rgb = color.map(linear_to_srgb);
    [to_byte(rgb[2]), to_byte(rgb[1]), to_byte(rgb[0]), 255]
}

fn to_byte(value: f32) -> u8 {
    (value * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_layout_has_multi_probe_fixtures_and_artnet_zero() {
        let layout = GeneratedLayout::new(100);
        assert_eq!(layout.probe_count(), 10_000);
        assert_eq!(layout.fixtures.len(), 100);
        assert_eq!(layout.fixtures[0].start_universe, 0);
        assert_eq!(layout.fixtures[0].start_channel, 1);
        assert_eq!(layout.fixtures[1].start_universe, 1);
        assert!(layout.positions.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn dmx_frame_preserves_fixture_channels_and_never_splits() {
        let layout = GeneratedLayout::new(2);
        let colors = vec![[1.0, 0.0, 0.0, 1.0]; layout.probe_count()];
        let frame = build_dmx_frame(&layout, &colors);
        let channel_count = layout.fixtures[0].channel_count();
        let first = frame.get(0).unwrap();
        assert_eq!(&first[..3], &[255, 0, 0]);
        assert_eq!(first[channel_count - 1], 255);
        assert!(first[channel_count..].iter().all(|v| *v == 0));
        let second = frame.get(1).unwrap();
        assert_eq!(&second[..3], &[255, 0, 0]);
        assert_eq!(second[channel_count - 1], 255);
        assert!(frame.get(2).is_none());
    }

    #[test]
    fn sacn_output_shifts_artnet_universe_zero_to_one() {
        let layout = GeneratedLayout::new(2);
        let colors = vec![[1.0, 0.0, 0.0, 1.0]; layout.probe_count()];
        let frame = to_sacn_frame(&build_dmx_frame(&layout, &colors));
        assert!(frame.get(0).is_none());
        assert_eq!(&frame.get(1).unwrap()[..3], &[255, 0, 0]);
        assert_eq!(&frame.get(2).unwrap()[..3], &[255, 0, 0]);
        assert!(frame.get(3).is_none());
    }

    /// Nothing goes on a network unless asked, and each named destination
    /// gets exactly its own sender.
    #[test]
    fn senders_follow_the_options() {
        let (artnet, sacn) = senders(&ProbeOptions::default()).expect("no destinations");
        assert!(artnet.is_none() && sacn.is_none());
        let loopback = Dest::Unicast(std::net::Ipv4Addr::LOCALHOST);
        let (artnet, sacn) = senders(&ProbeOptions {
            artnet: Some(loopback),
            ..Default::default()
        })
        .expect("loopback Art-Net");
        assert!(artnet.is_some() && sacn.is_none());
    }

    #[test]
    fn evaluation_cadence_reaches_44hz_at_60fps() {
        let start = Instant::now();
        let interval = Duration::from_secs_f64(1.0 / 44.0);
        let mut next = start;
        let mut evaluations = 0;
        for frame in 0..600 {
            let now = start + Duration::from_secs_f64(frame as f64 / 60.0);
            if now >= next {
                evaluations += 1;
                next = advance_evaluation_deadline(now, next, interval);
            }
        }
        assert!((439..=441).contains(&evaluations));

        let late = start + Duration::from_secs(1);
        assert_eq!(
            advance_evaluation_deadline(late, start, interval),
            late + interval
        );
    }

    #[test]
    fn srgb_conversion_does_not_clip_hdr_input_into_invalid_bytes() {
        assert_eq!(to_byte(linear_to_srgb(1.0)), 255);
        assert_eq!(to_byte(linear_to_srgb(-1.0)), 0);
        assert_eq!(to_byte(linear_to_srgb(4.0)), 255);
    }

    #[test]
    fn variable_length_bars_pack_contiguously() {
        let layout = GeneratedLayout::from_bars(vec![
            ("one".to_owned(), vec![[0.0, 0.0, 0.0, 1.0]]),
            ("two".to_owned(), vec![[0.0, 0.0, 0.0, 1.0]; 2]),
        ])
        .unwrap();
        let frame = build_dmx_frame(
            &layout,
            &[
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
            ],
        );
        let data = frame.get(0).unwrap();
        assert_eq!(layout.fixtures[1].start_channel, 5);
        assert_eq!(&data[..4], &[255, 0, 0, 255]);
        assert_eq!(&data[4..11], &[0, 255, 0, 0, 255, 0, 255]);
    }

    /// Hosts feed these bytes to a BGRA pipeline: blue first, red third.
    #[test]
    fn display_bgra_is_blue_green_red_alpha() {
        assert_eq!(display_bgra([1.0, 0.0, 0.0, 1.0]), [0, 0, 255, 255]);
        assert_eq!(display_bgra([0.0, 0.0, 1.0, 0.0]), [255, 0, 0, 255]);
    }

    /// Six 91-channel bars from universe 2 channel 500: the first does not fit
    /// in what is left, five fill universe 3, the sixth starts universe 4.
    #[test]
    fn patch_from_starts_where_asked_and_never_splits() {
        let bar = vec![[0.0, 0.0, 0.0, 1.0]; 30];
        let mut layout =
            GeneratedLayout::from_bars((0..6).map(|i| (format!("LED_{i}"), bar.clone())).collect())
                .unwrap();
        layout.patch_from(2, 500);
        let patch: Vec<_> = layout
            .fixtures
            .iter()
            .map(|f| (f.start_universe, f.start_channel))
            .collect();
        assert_eq!(
            patch,
            [(3, 1), (3, 92), (3, 183), (3, 274), (3, 365), (4, 1)]
        );
        let frame = build_dmx_frame(&layout, &vec![[1.0, 1.0, 1.0, 1.0]; 180]);
        assert!(frame.get(2).is_none() && frame.get(4).is_some());
    }
}
