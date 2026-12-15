//! A channel that contributes nothing to the composite (opacity 0, muted,
//! soloed away) is skipped entirely — unless the host still reads its output
//! elsewhere, as a video router does, and asks for it with `render_hidden`.
//!
//! GPU test: opt in with `RUSTJAY_GPU_TESTS=1`, like the keying test.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustjay_core::{EffectInput, EffectInstance, EngineState, RenderCtx, RenderTarget, Vertex};
use rustjay_mixer::{Channel, Mixer};
use rustjay_render::Texture;

fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
    if std::env::var("RUSTJAY_GPU_TESTS").as_deref() != Ok("1") {
        eprintln!("RUSTJAY_GPU_TESTS != 1 — skipping render_hidden GPU test");
        return None;
    }
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .ok()?;
        adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .ok()
    })
}

/// Counts how often the mixer asked it to draw.
struct Counting(Arc<AtomicUsize>);

impl EffectInstance for Counting {
    fn render_to(
        &mut self,
        _ctx: &mut RenderCtx<'_>,
        _inputs: &[EffectInput<'_>],
        _target: RenderTarget<'_>,
        _engine: &EngineState,
    ) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn hidden_channels_render_only_when_the_host_asks() {
    let Some((device, queue)) = gpu() else {
        return;
    };
    let vertex_buffer = wgpu::util::DeviceExt::create_buffer_init(
        &device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("render_hidden quad"),
            contents: bytemuck::cast_slice(&Vertex::quad_vertices()),
            usage: wgpu::BufferUsages::VERTEX,
        },
    );
    for (render_hidden, muted, expected) in [
        (false, false, 0),
        (true, false, 1),
        // Muted is hidden too; an inactive channel stays skipped regardless.
        (true, true, 1),
    ] {
        let renders = Arc::new(AtomicUsize::new(0));
        let mut channel = Channel::new("a", "A", Box::new(Counting(renders.clone())));
        channel.opacity = 0.0;
        channel.mute = muted;
        channel.render_hidden = render_hidden;
        let mut mixer = Mixer::new();
        mixer.add_channel(channel).unwrap();
        let out = Texture::create_render_target(&device, 4, 4, "render_hidden out");
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        mixer.render_to(
            &mut RenderCtx {
                device: &device,
                queue: &queue,
                encoder: &mut encoder,
                vertex_buffer: &vertex_buffer,
            },
            &[],
            RenderTarget {
                view: &out.view,
                size: [4, 4],
            },
            &EngineState::default(),
        );
        queue.submit(Some(encoder.finish()));
        assert_eq!(
            renders.load(Ordering::Relaxed),
            expected,
            "render_hidden={render_hidden} muted={muted}"
        );
    }
    // Inactive (no content): never rendered, even when asked.
    let renders = Arc::new(AtomicUsize::new(0));
    let mut channel = Channel::new("b", "B", Box::new(Counting(renders.clone())));
    channel.active = false;
    channel.render_hidden = true;
    let mut mixer = Mixer::new();
    mixer.add_channel(channel).unwrap();
    let out = Texture::create_render_target(&device, 4, 4, "render_hidden out");
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    mixer.render_to(
        &mut RenderCtx {
            device: &device,
            queue: &queue,
            encoder: &mut encoder,
            vertex_buffer: &vertex_buffer,
        },
        &[],
        RenderTarget {
            view: &out.view,
            size: [4, 4],
        },
        &EngineState::default(),
    );
    queue.submit(Some(encoder.finish()));
    assert_eq!(renders.load(Ordering::Relaxed), 0, "inactive stays skipped");
}
