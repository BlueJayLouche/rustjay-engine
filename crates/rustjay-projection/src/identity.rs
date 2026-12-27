//! Identity stage — blits input to output unchanged.
//!
//! Also houses the shared `BlitPipeline` used by other projection stages for
//! fullscreen texture copies.

use crate::stage::ProjectionStage;
use rustjay_core::RenderCtx;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct BlitParams {
    uv_scale: [f32; 2],
    uv_offset: [f32; 2],
    uv_crop: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
pub struct BlitVertex {
    pub position: [f32; 2],
    pub texcoord: [f32; 2],
}

impl BlitVertex {
    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
            ],
        }
    }
}

pub struct BlitPipeline {
    pub(crate) pipeline: wgpu::RenderPipeline,
    /// The same blit with colour times the blend constant: see [`Self::set_gain`].
    pipeline_gain: wgpu::RenderPipeline,
    gain: f32,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    sampler_nearest: wgpu::Sampler,
    params_buffer: wgpu::Buffer,
}

impl BlitPipeline {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Projection Blit Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/blit.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Projection Blit BGL"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Projection Blit Pipeline Layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            ..Default::default()
        });

        let make = |label, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(BlitVertex::desc())],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target_format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = make("Projection Blit Pipeline", None);
        // Colour and alpha times the blend constant: a gain without touching
        // the uniform other stages share the layout of.
        let pipeline_gain = make(
            "Projection Blit Pipeline (gain)",
            Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Constant,
                    dst_factor: wgpu::BlendFactor::Zero,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Constant,
                    dst_factor: wgpu::BlendFactor::Zero,
                    operation: wgpu::BlendOperation::Add,
                },
            }),
        );

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Projection Blit Linear Sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Projection Blit Nearest Sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let params_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Projection Blit Params"),
            contents: bytemuck::cast_slice(&[BlitParams {
                uv_scale: [1.0, 1.0],
                uv_offset: [0.0, 0.0],
                uv_crop: [0.0, 0.0, 1.0, 1.0],
            }]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        Self {
            pipeline,
            pipeline_gain,
            gain: 1.0,
            bind_group_layout,
            sampler,
            sampler_nearest,
            params_buffer,
        }
    }

    /// Scale the colour and alpha of every later blit by `gain`: Master
    /// Dim on a picture that wasn't dimmed upstream, such as a layer's own
    /// texture (kovvbojAV/kovvboj#69). 1.0, the default, is a plain copy.
    pub fn set_gain(&mut self, gain: f32) {
        self.gain = gain.clamp(0.0, 1.0);
    }

    pub fn set_uv_transform(
        &self,
        queue: &wgpu::Queue,
        scale: [f32; 2],
        offset: [f32; 2],
        uv_crop: [f32; 4],
    ) {
        queue.write_buffer(
            &self.params_buffer,
            0,
            bytemuck::cast_slice(&[BlitParams {
                uv_scale: scale,
                uv_offset: offset,
                uv_crop,
            }]),
        );
    }

    pub fn create_bind_group(
        &self,
        device: &wgpu::Device,
        source_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        self.create_bind_group_with_sampler(device, source_view, &self.sampler)
    }

    pub fn create_bind_group_nearest(
        &self,
        device: &wgpu::Device,
        source_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        self.create_bind_group_with_sampler(device, source_view, &self.sampler_nearest)
    }

    /// Nearest sampler with a caller-supplied uniform buffer (e.g. per-tile atlas params).
    pub fn create_bind_group_nearest_with_uniform(
        &self,
        device: &wgpu::Device,
        source_view: &wgpu::TextureView,
        uniform_buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        self.create_bind_group_with_sampler_and_uniform(
            device,
            source_view,
            &self.sampler_nearest,
            uniform_buffer,
        )
    }

    fn create_bind_group_with_sampler(
        &self,
        device: &wgpu::Device,
        source_view: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
    ) -> wgpu::BindGroup {
        self.create_bind_group_with_sampler_and_uniform(
            device,
            source_view,
            sampler,
            &self.params_buffer,
        )
    }

    fn create_bind_group_with_sampler_and_uniform(
        &self,
        device: &wgpu::Device,
        source_view: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
        uniform_buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Projection Blit Bind Group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform_buffer.as_entire_binding(),
                },
            ],
        })
    }

    pub fn blit(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        bind_group: &wgpu::BindGroup,
        dest_view: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Projection Blit Pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dest_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if self.gain < 1.0 {
            pass.set_pipeline(&self.pipeline_gain);
            let g = f64::from(self.gain);
            pass.set_blend_constant(wgpu::Color {
                r: g,
                g,
                b: g,
                a: g,
            });
        } else {
            pass.set_pipeline(&self.pipeline);
        }
        pass.set_vertex_buffer(0, vertex_buffer.slice(..));
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..6, 0..1);
    }
}

/// Uses nearest sampling for bit-exact snapshot tests (REQ-08.6).
pub struct IdentityStage {
    blit: BlitPipeline,
    vertex_buffer: wgpu::Buffer,
    cached_bind_group: Option<wgpu::BindGroup>,
    cached_input_ptr: Option<usize>,
}

impl IdentityStage {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let blit = BlitPipeline::new(device, format);
        let vertices: &[BlitVertex] = &[
            BlitVertex {
                position: [-1.0, -1.0],
                texcoord: [0.0, 1.0],
            },
            BlitVertex {
                position: [1.0, -1.0],
                texcoord: [1.0, 1.0],
            },
            BlitVertex {
                position: [-1.0, 1.0],
                texcoord: [0.0, 0.0],
            },
            BlitVertex {
                position: [-1.0, 1.0],
                texcoord: [0.0, 0.0],
            },
            BlitVertex {
                position: [1.0, -1.0],
                texcoord: [1.0, 1.0],
            },
            BlitVertex {
                position: [1.0, 1.0],
                texcoord: [1.0, 0.0],
            },
        ];
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Projection Identity Vertex Buffer"),
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        Self {
            blit,
            vertex_buffer,
            cached_bind_group: None,
            cached_input_ptr: None,
        }
    }
}

impl ProjectionStage for IdentityStage {
    fn label(&self) -> &str {
        "identity"
    }

    fn render(
        &mut self,
        ctx: &mut RenderCtx<'_>,
        input: &wgpu::TextureView,
        _input_texture: Option<&wgpu::Texture>,
        output: &wgpu::TextureView,
        _output_size: [u32; 2],
    ) {
        let input_ptr = input as *const _ as usize;
        let bind_group = if self.cached_input_ptr == Some(input_ptr) {
            self.cached_bind_group.as_ref().unwrap()
        } else {
            let bg = self.blit.create_bind_group_nearest(ctx.device, input);
            self.cached_bind_group = Some(bg);
            self.cached_input_ptr = Some(input_ptr);
            self.cached_bind_group.as_ref().unwrap()
        };
        self.blit
            .blit(ctx.encoder, bind_group, output, &self.vertex_buffer);
    }

    fn on_input_changed(&mut self, _device: &wgpu::Device, _size: [u32; 2]) {
        self.cached_bind_group = None;
        self.cached_input_ptr = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::init_wgpu;
    use rustjay_core::RenderCtx;

    /// A gain scales the blit's colour and alpha: Master Dim on a
    /// headless output fed from a layer (kovvbojAV/kovvboj#69).
    #[test]
    fn a_gain_dims_the_blit() {
        let (device, queue) = pollster::block_on(init_wgpu());
        let white = [255, 255, 255, 255];
        let (_src, src_view) =
            crate::test_harness::create_solid_texture(&device, &queue, 2, 2, white);
        let mut stage = IdentityStage::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        let bind_group = stage.blit.create_bind_group(&device, &src_view);
        for (gain, want) in [(1.0, 255u8), (0.5, 128), (0.0, 0)] {
            stage.blit.set_gain(gain);
            let (out, out_view) = crate::test_harness::create_output_texture(&device, 2, 2);
            let mut encoder = device.create_command_encoder(&Default::default());
            stage
                .blit
                .blit(&mut encoder, &bind_group, &out_view, &stage.vertex_buffer);
            queue.submit([encoder.finish()]);
            let px = crate::test_harness::readback_rgba8(&device, &queue, &out, 2, 2);
            assert!(
                px[0].abs_diff(want) <= 1 && px[3].abs_diff(want) <= 1,
                "gain {gain}: {:?}",
                &px[..4]
            );
        }
    }

    #[test]
    fn projection_stage_is_object_safe() {
        let _stages: Vec<Box<dyn ProjectionStage>> = vec![];
    }

    fn create_checkerboard_texture(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let size = wgpu::Extent3d {
            width: 2,
            height: 2,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Test Checkerboard"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // 2×2 checkerboard: TL white, TR black, BL black, BR white
        let data: &[u8] = &[
            255, 255, 255, 255, // white
            0, 0, 0, 255, // black
            0, 0, 0, 255, // black
            255, 255, 255, 255, // white
        ];
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(2 * 4),
                rows_per_image: None,
            },
            size,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn create_output_texture(
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Test Output"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn readback_rgba8(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let bytes_per_row = (width * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Readback"),
            size: (bytes_per_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Readback Encoder"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(std::iter::once(encoder.finish()));

        let slice = buffer.slice(..);
        let mapped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mapped_clone = std::sync::Arc::clone(&mapped);
        slice.map_async(wgpu::MapMode::Read, move |_| {
            mapped_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let start = std::time::Instant::now();
        let timeout = std::time::Duration::from_secs(5);
        while !mapped.load(std::sync::atomic::Ordering::SeqCst) && start.elapsed() < timeout {
            device.poll(wgpu::PollType::Poll).ok();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let data = slice
            .get_mapped_range()
            .expect("buffer mapped by map_async");
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for row in 0..height {
            let start = (row * bytes_per_row) as usize;
            out.extend_from_slice(&data[start..start + (width * 4) as usize]);
        }
        drop(data);
        buffer.unmap();
        out
    }

    #[test]
    fn identity_snapshot() {
        let (device, queue) = pollster::block_on(init_wgpu());

        let (_input_tex, input_view) = create_checkerboard_texture(&device, &queue);
        let (_output_tex, output_view) = create_output_texture(&device, 2, 2);

        let mut stage = IdentityStage::new(&device, wgpu::TextureFormat::Rgba8Unorm);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Identity Test Encoder"),
        });
        let dummy_vb = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Dummy VB"),
            size: 64,
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        });
        let mut ctx = RenderCtx {
            device: &device,
            queue: &queue,
            encoder: &mut encoder,
            vertex_buffer: &dummy_vb,
        };
        stage.render(
            &mut ctx,
            &input_view,
            Some(&_input_tex),
            &output_view,
            [2, 2],
        );
        queue.submit(std::iter::once(encoder.finish()));

        let pixels = readback_rgba8(&device, &queue, &_output_tex, 2, 2);

        // Expected: TL white, TR black, BL black, BR white (row-major)
        assert_eq!(&pixels[0..4], &[255, 255, 255, 255]);
        assert_eq!(&pixels[4..8], &[0, 0, 0, 255]);
        assert_eq!(&pixels[8..12], &[0, 0, 0, 255]);
        assert_eq!(&pixels[12..16], &[255, 255, 255, 255]);
    }
}
