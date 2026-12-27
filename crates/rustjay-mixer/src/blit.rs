//! Simple passthrough blit: copies a source texture to a destination target.
//!
//! Used by the mixer for the final composite → output copy. Unlike
//! `rustjay-render`'s `BlitPipeline`, this has no HSB correction — it is a
//! straight texture-to-screen copy.

use rustjay_core::Vertex;

pub struct BlitPipeline {
    pipeline: wgpu::RenderPipeline,
    /// Same blit, but forcing alpha to 1 — see [`BlitPipeline::blit_opaque`].
    pipeline_opaque: wgpu::RenderPipeline,
    /// Same blit, premultiplying — see [`BlitPipeline::blit_premultiplied`].
    pipeline_premultiplied: wgpu::RenderPipeline,
    /// Same blit, scaling colour by a gain — see [`BlitPipeline::blit_gain`].
    pipeline_gain: wgpu::RenderPipeline,
    /// Unpacks packed 4:2:2 — see [`BlitPipeline::blit_uyvy`].
    pipeline_uyvy: wgpu::RenderPipeline,
    /// Combines two NV12 planes — see [`BlitPipeline::blit_nv12`].
    pipeline_nv12: wgpu::RenderPipeline,
    /// Two-texture layout for the NV12 pipeline.
    nv12_layout: wgpu::BindGroupLayout,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl BlitPipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Mixer Blit Shader"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
                struct VertexOutput {
                    @builtin(position) position: vec4<f32>,
                    @location(0) texcoord: vec2<f32>,
                };

                @group(0) @binding(0) var source_tex: texture_2d<f32>;
                @group(0) @binding(1) var source_sampler: sampler;

                @vertex
                fn vs_main(@location(0) position: vec2<f32>, @location(1) texcoord: vec2<f32>) -> VertexOutput {
                    var out: VertexOutput;
                    out.position = vec4<f32>(position, 0.0, 1.0);
                    out.texcoord = texcoord;
                    return out;
                }

                @fragment
                fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
                    return textureSample(source_tex, source_sampler, in.texcoord);
                }

                @fragment
                fn fs_opaque(in: VertexOutput) -> @location(0) vec4<f32> {
                    let c = textureSample(source_tex, source_sampler, in.texcoord);
                    return vec4<f32>(c.rgb, 1.0);
                }

                @fragment
                fn fs_premultiplied(in: VertexOutput) -> @location(0) vec4<f32> {
                    let c = textureSample(source_tex, source_sampler, in.texcoord);
                    return vec4<f32>(c.rgb * c.a, c.a);
                }

                @group(0) @binding(2) var chroma_tex: texture_2d<f32>;

                // Biplanar NV12, as VideoToolbox hands it back: a full-size
                // luma plane and a half-size plane of interleaved Cb/Cr.
                // Chroma is sampled, not loaded — bilinear across the
                // half-resolution plane is the interpolation you want.
                @fragment
                fn fs_nv12(in: VertexOutput) -> @location(0) vec4<f32> {
                    let y = textureSample(source_tex, source_sampler, in.texcoord).r;
                    let cbcr = textureSample(chroma_tex, source_sampler, in.texcoord).rg;
                    let u = cbcr.r - 0.5;
                    let v = cbcr.g - 0.5;
                    let yy = (y - 0.0627451) * 1.164383;
                    return vec4<f32>(
                        yy + 1.792741 * v,
                        yy - 0.213249 * u - 0.532909 * v,
                        yy + 2.112402 * u,
                        1.0,
                    );
                }

                // Packed 4:2:2. The source texture is half-width RGBA where each
                // texel holds U, Y0, V, Y1 — so one texel covers two output
                // pixels and the low bit of x picks which luma to use.
                // textureLoad, not textureSample: filtering across a texel would
                // blend two different pixels' luma together.
                @fragment
                fn fs_uyvy(in: VertexOutput) -> @location(0) vec4<f32> {
                    let packed = textureDimensions(source_tex);
                    let out_w = f32(packed.x) * 2.0;
                    let px = u32(clamp(in.texcoord.x, 0.0, 0.9999) * out_w);
                    let py = u32(clamp(in.texcoord.y, 0.0, 0.9999) * f32(packed.y));
                    let t = textureLoad(source_tex, vec2<u32>(px / 2u, py), 0);
                    let y = select(t.a, t.g, (px & 1u) == 0u);
                    let u = t.r - 0.5;
                    let v = t.b - 0.5;
                    // BT.709 limited range, staying display-referred like every
                    // other source in the graph.
                    let yy = (y - 0.0627451) * 1.164383;
                    return vec4<f32>(
                        yy + 1.792741 * v,
                        yy - 0.213249 * u - 0.532909 * v,
                        yy + 2.112402 * u,
                        1.0,
                    );
                }
                "#
                .into(),
            ),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Mixer Blit BGL"),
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
            ],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Mixer Blit Pipeline Layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            ..Default::default()
        });

        let pipeline = render_pipeline(
            device,
            &shader,
            &pipeline_layout,
            format,
            "Mixer Blit Pipeline",
            "fs_main",
        );

        let pipeline_opaque = render_pipeline(
            device,
            &shader,
            &pipeline_layout,
            format,
            "Mixer Blit Pipeline (opaque)",
            "fs_opaque",
        );
        let pipeline_premultiplied = render_pipeline(
            device,
            &shader,
            &pipeline_layout,
            format,
            "Mixer Blit Pipeline (premultiplied)",
            "fs_premultiplied",
        );

        // Colour and alpha times the blend constant: a gain with no uniform,
        // so the bind group stays the plain blit's. Alpha fades too, so a
        // dimmed-out output is transparent where it's composited (Syphon,
        // NDI with alpha) and black where alpha is ignored.
        let gain = wgpu::BlendState {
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
        };
        let pipeline_gain = render_pipeline_blended(
            device,
            &shader,
            &pipeline_layout,
            format,
            "Mixer Blit Pipeline (gain)",
            "fs_main",
            Some(gain),
        );

        let pipeline_uyvy = render_pipeline(
            device,
            &shader,
            &pipeline_layout,
            format,
            "Mixer Blit Pipeline (UYVY)",
            "fs_uyvy",
        );

        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let nv12_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Mixer Blit NV12 BGL"),
            entries: &[
                texture_entry(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(2),
            ],
        });
        let nv12_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Mixer Blit NV12 Pipeline Layout"),
            bind_group_layouts: &[Some(&nv12_layout)],
            ..Default::default()
        });
        let pipeline_nv12 = render_pipeline(
            device,
            &shader,
            &nv12_pipeline_layout,
            format,
            "Mixer Blit Pipeline (NV12)",
            "fs_nv12",
        );

        Self {
            pipeline,
            pipeline_opaque,
            pipeline_premultiplied,
            pipeline_gain,
            pipeline_uyvy,
            pipeline_nv12,
            nv12_layout,
            bind_group_layout,
            sampler,
        }
    }

    /// Copy `source` to `dest`, alpha and all.
    pub fn blit(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        dest: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
    ) {
        self.blit_with(
            device,
            encoder,
            source,
            dest,
            vertex_buffer,
            (&self.pipeline, None),
        );
    }

    /// Copy `source` to `dest` with its colour and alpha scaled by `gain`: a
    /// dimmer.
    pub fn blit_gain(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        dest: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
        gain: f32,
    ) {
        let pipeline = &self.pipeline_gain;
        self.blit_with(
            device,
            encoder,
            source,
            dest,
            vertex_buffer,
            (pipeline, Some(gain)),
        );
    }

    /// Copy `source` to `dest`, forcing alpha to 1.
    ///
    /// For frames arriving from outside the app, where the alpha channel is not
    /// meaningful. A Syphon publisher that only ever writes RGB leaves alpha at
    /// whatever the shared surface was initialised to — zero — and the layer
    /// then composites to nothing on its own and dims anything beneath it.
    pub fn blit_opaque(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        dest: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
    ) {
        self.blit_with(
            device,
            encoder,
            source,
            dest,
            vertex_buffer,
            (&self.pipeline_opaque, None),
        );
    }

    /// Copy a straight-alpha `source` to `dest` with its colour multiplied by
    /// its alpha.
    ///
    /// For consumers that expect premultiplied alpha, such as egui. Layers keep
    /// straight alpha, so a white-on-transparent text layer copied as-is shows
    /// there as a white box.
    pub fn blit_premultiplied(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        dest: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
    ) {
        self.blit_with(
            device,
            encoder,
            source,
            dest,
            vertex_buffer,
            (&self.pipeline_premultiplied, None),
        );
    }

    /// Copy `source` to `dest`, unpacking packed 4:2:2 on the way.
    ///
    /// `source` must be a half-width RGBA texture holding UYVY bytes. Asking a
    /// sender for its native 4:2:2 rather than BGRA halves the upload and skips
    /// the CPU colour convert — for NDI that convert was costing far more in
    /// libdispatch contention than in arithmetic.
    pub fn blit_uyvy(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        dest: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
    ) {
        self.blit_with(
            device,
            encoder,
            source,
            dest,
            vertex_buffer,
            (&self.pipeline_uyvy, None),
        );
    }

    /// Combine an NV12 luma and chroma plane into `dest`.
    ///
    /// The two planes are the surface a hardware decoder wrote into, imported
    /// rather than copied, so this is where the pixels are read for the first
    /// time since VideoToolbox produced them.
    pub fn blit_nv12(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        luma: &wgpu::TextureView,
        chroma: &wgpu::TextureView,
        dest: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
    ) {
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Mixer Blit NV12 Bind Group"),
            layout: &self.nv12_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(luma),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(chroma),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Mixer Blit NV12 Pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dest,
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
        pass.set_pipeline(&self.pipeline_nv12);
        pass.set_vertex_buffer(0, vertex_buffer.slice(..));
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..6, 0..1);
    }

    fn blit_with(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        dest: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
        (pipeline, gain): (&wgpu::RenderPipeline, Option<f32>),
    ) {
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Mixer Blit Bind Group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Mixer Blit Pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dest,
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
        pass.set_pipeline(pipeline);
        if let Some(g) = gain {
            let g = f64::from(g);
            pass.set_blend_constant(wgpu::Color {
                r: g,
                g,
                b: g,
                a: g,
            });
        }
        pass.set_vertex_buffer(0, vertex_buffer.slice(..));
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..6, 0..1);
    }
}

/// A full-screen-quad pipeline drawing `entry` from the blit shader, without blending.
fn render_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    label: &str,
    entry: &str,
) -> wgpu::RenderPipeline {
    render_pipeline_blended(device, shader, layout, format, label, entry, None)
}

fn render_pipeline_blended(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    label: &str,
    entry: &str,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(Vertex::desc())],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}
