//! `BlitPipeline::blit_premultiplied`: hand a straight-alpha frame (a text
//! layer, a PNG with alpha) to a consumer that expects premultiplied alpha,
//! such as egui. Copied as-is, a white-on-transparent frame shows as a white
//! box there.
//!
//! GPU test: opt in with `RUSTJAY_GPU_TESTS=1`, like the keying test.

use rustjay_core::Vertex;
use rustjay_mixer::BlitPipeline;

const ROW: u32 = 256; // copy_texture_to_buffer wants a 256-byte aligned row

#[test]
fn premultiplied_blit_scales_colour_by_alpha() {
    if std::env::var("RUSTJAY_GPU_TESTS").as_deref() != Ok("1") {
        eprintln!("RUSTJAY_GPU_TESTS != 1 — skipping premultiplied blit GPU test");
        return;
    }
    let (device, queue) = pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .expect("no wgpu adapter");
        adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .expect("no wgpu device")
    });
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = |usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("premultiplied blit test"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    // White at a quarter alpha, as a text rasteriser leaves a glyph's edge.
    let source = texture(wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
    queue.write_texture(
        source.as_image_copy(),
        &[255, 255, 255, 64],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let dest = texture(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
    let quad = wgpu::util::DeviceExt::create_buffer_init(
        &device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("premultiplied blit test quad"),
            contents: bytemuck::cast_slice(&Vertex::quad_vertices()),
            usage: wgpu::BufferUsages::VERTEX,
        },
    );
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("premultiplied blit test readback"),
        size: u64::from(ROW),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    BlitPipeline::new(&device, format).blit_premultiplied(
        &device,
        &mut encoder,
        &source.create_view(&wgpu::TextureViewDescriptor::default()),
        &dest.create_view(&wgpu::TextureViewDescriptor::default()),
        &quad,
    );
    encoder.copy_texture_to_buffer(
        dest.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ROW),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));
    readback.slice(..).map_async(wgpu::MapMode::Read, |result| {
        result.expect("map_async");
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let pixel = readback.slice(..).get_mapped_range().expect("mapped")[..4].to_vec();
    for (channel, value) in pixel.iter().enumerate() {
        assert!(
            value.abs_diff(64) <= 1,
            "channel {channel}: {value}, want 64 (white × a quarter alpha): {pixel:?}"
        );
    }
}
