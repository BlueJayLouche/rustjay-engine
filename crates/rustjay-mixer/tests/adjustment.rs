//! Adjustment channels: an effect layer that processes everything composited
//! beneath it, as a Resolume Effect Clip does, instead of drawing its own image.
//!
//! The mixer used to render every channel before compositing anything, so no
//! channel could see the stack below it. An adjustment channel is rendered in
//! the composite pass instead, with the accumulator so far as its input.
//!
//! GPU test: opt in with `RUSTJAY_GPU_TESTS=1`, like the keying test.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustjay_core::{EffectInput, EffectInstance, EngineState, RenderCtx, RenderTarget, Vertex};
use rustjay_mixer::{BlendMode, BlitPipeline, Channel, Mixer};
use rustjay_render::Texture;

const SIZE: u32 = 64;
const ROW: u32 = 256; // copy_texture_to_buffer wants a 256-byte aligned row

fn gpu_enabled() -> bool {
    std::env::var("RUSTJAY_GPU_TESTS").as_deref() == Ok("1")
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    quad_vb: wgpu::Buffer,
}

fn init_gpu() -> Option<Gpu> {
    if !gpu_enabled() {
        eprintln!("RUSTJAY_GPU_TESTS != 1 — skipping adjustment GPU test");
        return None;
    }
    let (device, queue) = pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                ..Default::default()
            })
            .await
            .expect("no wgpu adapter");
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                label: Some("Adjustment Test Device"),
                memory_hints: wgpu::MemoryHints::default(),
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            })
            .await
            .expect("no wgpu device")
    });
    let quad_vb = wgpu::util::DeviceExt::create_buffer_init(
        &device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("Adjustment Test Quad VB"),
            contents: bytemuck::cast_slice(&Vertex::quad_vertices()),
            usage: wgpu::BufferUsages::VERTEX,
        },
    );
    Some(Gpu {
        device,
        queue,
        quad_vb,
    })
}

/// A layer source that paints one opaque grey level. The same byte in all
/// three colour channels, so the test says nothing about BGRA/RGBA ordering.
struct SolidSource {
    tex: Texture,
    blit: BlitPipeline,
}

impl SolidSource {
    fn new(gpu: &Gpu, level: u8) -> Self {
        let tex = Texture::create_render_target(&gpu.device, SIZE, SIZE, "solid source");
        let px: Vec<u8> = [level, level, level, 0xFF]
            .iter()
            .copied()
            .cycle()
            .take((SIZE * SIZE * 4) as usize)
            .collect();
        tex.update(&gpu.queue, &px);
        Self {
            tex,
            blit: BlitPipeline::new(&gpu.device, rustjay_core::working_format()),
        }
    }
}

impl EffectInstance for SolidSource {
    fn render_to(
        &mut self,
        ctx: &mut RenderCtx<'_>,
        _inputs: &[EffectInput<'_>],
        target: RenderTarget<'_>,
        _engine: &EngineState,
    ) {
        self.blit.blit(
            ctx.device,
            ctx.encoder,
            &self.tex.view,
            target.view,
            ctx.vertex_buffer,
        );
    }
}

/// Render the mixer once and read the first output pixel back.
fn render_and_read(gpu: &Gpu, mixer: &mut Mixer, engine: &EngineState) -> [u8; 4] {
    let out = Texture::create_render_target(&gpu.device, SIZE, SIZE, "out");
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    {
        let mut ctx = RenderCtx {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            vertex_buffer: &gpu.quad_vb,
        };
        mixer.render_to(
            &mut ctx,
            &[],
            RenderTarget {
                view: &out.view,
                size: [SIZE, SIZE],
            },
            engine,
        );
    }
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (ROW * SIZE) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &out.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ROW),
                rows_per_image: Some(SIZE),
            },
        },
        wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit(Some(encoder.finish()));

    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&done);
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |res| {
        res.expect("map_async");
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    while !done.load(std::sync::atomic::Ordering::SeqCst) {
        gpu.device.poll(wgpu::PollType::Poll).ok();
        std::thread::yield_now();
    }
    let data = buffer
        .slice(..)
        .get_mapped_range()
        .expect("buffer mapped by map_async");
    [data[0], data[1], data[2], data[3]]
}

/// Copies its input through unchanged, or draws transparent without one, and
/// counts its renders.
struct CopyInput(BlitPipeline, Arc<AtomicUsize>);

impl EffectInstance for CopyInput {
    fn render_to(
        &mut self,
        ctx: &mut RenderCtx<'_>,
        inputs: &[EffectInput<'_>],
        target: RenderTarget<'_>,
        _engine: &EngineState,
    ) {
        self.1.fetch_add(1, Ordering::Relaxed);
        match inputs.first() {
            Some(input) => self.0.blit(
                ctx.device,
                ctx.encoder,
                input.view,
                target.view,
                ctx.vertex_buffer,
            ),
            None => {
                ctx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("transparent"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target.view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
            }
        }
    }
}

/// Grey below, an adjustment layer that differences the stack beneath it with
/// itself (so it turns black only if it really received that stack), then a
/// darker grey added on top, which the adjustment must not touch.
#[test]
fn an_adjustment_channel_processes_only_what_lies_beneath_it() {
    let Some(gpu) = init_gpu() else { return };
    let engine = EngineState::new();

    for grouped in [false, true] {
        let mut mixer = Mixer::new();
        mixer.use_crossfader = false;
        let base = Channel::new("base", "base", Box::new(SolidSource::new(&gpu, 0x80)));
        let renders = Arc::new(AtomicUsize::new(0));
        let mut adjust = Channel::new(
            "adjust",
            "adjust",
            Box::new(CopyInput(
                BlitPipeline::new(&gpu.device, rustjay_core::working_format()),
                renders.clone(),
            )),
        );
        adjust.adjustment = true;
        adjust.blend_mode = BlendMode::Difference;
        let mut top = Channel::new("top", "top", Box::new(SolidSource::new(&gpu, 0x40)));
        top.blend_mode = BlendMode::Add;
        mixer.add_channel(base).unwrap();
        mixer.add_channel(adjust).unwrap();
        mixer.add_channel(top).unwrap();
        if grouped {
            mixer
                .group_channels(
                    "g",
                    "Group",
                    &["base".to_string(), "adjust".to_string(), "top".to_string()],
                )
                .expect("three layers make a group");
        }

        // Twice, so a cached bind group can't hide a stale input.
        for frame in 0..2 {
            let px = render_and_read(&gpu, &mut mixer, &engine);
            assert!(
                px[0].abs_diff(0x40) <= 2,
                "grouped={grouped} frame={frame}: grey 0x80 differenced with itself is black, \
                 plus 0x40 on top; got {px:?}"
            );
        }
        // Once a frame, in the composite pass only.
        assert_eq!(renders.load(Ordering::Relaxed), 2, "grouped={grouped}");
    }
}

/// Master Dim 0 is black and transparent on every output, even with a master
/// effect that lights a black picture (Invert, Levels, a generator): the dim
/// comes after the master chain, not before it (kovvbojAV/kovvboj#64). Half
/// dim halves colour and alpha, with a master effect and without one (the two
/// buffers the dimmed copy can land in).
#[test]
fn master_dim_comes_after_the_master_chain() {
    let Some(gpu) = init_gpu() else { return };
    let engine = EngineState::new();
    let mut mixer = Mixer::new();
    mixer.use_crossfader = false;
    let layer = Channel::new("l", "l", Box::new(SolidSource::new(&gpu, 0xC0)));
    mixer.add_channel(layer).unwrap();

    // No master effect: the layer, halved.
    mixer.master_dim = 0.5;
    let px = render_and_read(&gpu, &mut mixer, &engine);
    assert!(px[0].abs_diff(0x60) <= 2, "half dim of 0xC0: {px:?}");
    assert!(px[3].abs_diff(0x80) <= 2, "half dim fades alpha: {px:?}");

    // A master effect painting white over whatever it gets.
    mixer.add_master_effect(Box::new(SolidSource::new(&gpu, 0xFF)));
    mixer.master_dim = 0.0;
    let px = render_and_read(&gpu, &mut mixer, &engine);
    assert!(
        px[0] <= 1 && px[3] <= 1,
        "Dim 0 with a master effect lit the output: {px:?}"
    );
    mixer.master_dim = 0.5;
    let px = render_and_read(&gpu, &mut mixer, &engine);
    assert!(
        px[0].abs_diff(0x80) <= 2,
        "half dim of the master's white: {px:?}"
    );
    mixer.master_dim = 1.0;
    let px = render_and_read(&gpu, &mut mixer, &engine);
    assert_eq!(px, [0xFF; 4], "full level is the master's own picture");
}
