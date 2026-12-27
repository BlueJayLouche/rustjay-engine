//! # wgpu Renderer
//!
//! Main rendering engine. Generic over `EffectPlugin` so apps can supply
//! their own shader, uniforms, and GPU resources.

use crate::blit::BlitPipeline;
use crate::plugin_renderer::PluginRenderer;
use crate::texture::{InputTexture, PreviousFrameTexture, Texture};
use rustjay_core::{EffectInput, EffectPlugin, EngineState, Vertex};
use rustjay_io::OutputManager;

use anyhow::Result;
use std::sync::Arc;
use wgpu::util::DeviceExt;
use winit::window::Window;

/// The main wgpu rendering engine.
/// Map the app's present mode to wgpu's, clamping to one the surface actually
/// advertises. `Surface::configure` panics on an unsupported concrete mode
/// (e.g. `Mailbox` on a surface that only offers `[Fifo, Immediate]`), so fall
/// back to `Fifo`, which the spec guarantees is always available. The `Auto*`
/// modes are always valid — wgpu resolves them internally.
fn resolve_present_mode(
    requested: rustjay_core::PresentMode,
    supported: &[wgpu::PresentMode],
) -> wgpu::PresentMode {
    let desired = match requested {
        rustjay_core::PresentMode::AutoVsync => wgpu::PresentMode::AutoVsync,
        rustjay_core::PresentMode::Immediate => wgpu::PresentMode::Immediate,
        rustjay_core::PresentMode::Fifo => wgpu::PresentMode::Fifo,
        rustjay_core::PresentMode::Mailbox => wgpu::PresentMode::Mailbox,
    };
    match desired {
        wgpu::PresentMode::AutoVsync | wgpu::PresentMode::AutoNoVsync => desired,
        m if supported.contains(&m) => m,
        unsupported => {
            log::warn!(
                "Present mode {:?} not supported by surface (have {:?}); falling back to Fifo",
                unsupported,
                supported
            );
            wgpu::PresentMode::Fifo
        }
    }
}

pub struct WgpuEngine<P: EffectPlugin> {
    #[allow(dead_code)]
    instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: Arc<wgpu::Device>,
    pub queue: Arc<wgpu::Queue>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    /// Present modes the surface advertises — cached so the runtime reconfigure
    /// can clamp the requested mode without re-querying caps every frame.
    supported_present_modes: Vec<wgpu::PresentMode>,
    /// Last present mode requested by the app, so the per-frame reconfigure only
    /// re-resolves (and reconfigures/logs) when the setting actually changes.
    last_present_mode: rustjay_core::PresentMode,

    window_width: u32,
    window_height: u32,

    shared_state: Arc<std::sync::Mutex<EngineState>>,

    plugin_renderer: PluginRenderer<P>,
    blit_pipeline: BlitPipeline,

    pub render_target: Texture,
    pub input_texture: InputTexture,
    pub second_input_texture: InputTexture,
    second_input_view: Option<Arc<wgpu::TextureView>>,
    second_input_sampler: Option<Arc<wgpu::Sampler>>,
    second_input_cached_gen: u64,
    pub previous_frame: Option<PreviousFrameTexture>,

    vertex_buffer: wgpu::Buffer,
    blit_bind_group: wgpu::BindGroup,

    frame_count: u64,
    fps_last_time: std::time::Instant,
    fps_frame_count: u32,
    fps_current: f32,
    next_render_time: std::time::Instant,

    output_manager: OutputManager,
    /// Command buffers submitted with the main encoder to reduce total GPU submits.
    pending_commands: Vec<wgpu::CommandBuffer>,
}

impl<P: EffectPlugin> WgpuEngine<P> {
    /// The plugin instance this engine drives. The app moves the plugin in
    /// here at `resumed()`; preset save/load hooks need to reach it after.
    pub fn plugin(&self) -> &P {
        &self.plugin_renderer.plugin
    }

    /// Create a new `WgpuEngine` with the given window, state, and plugin.
    pub async fn new(
        instance: &wgpu::Instance,
        window: Arc<Window>,
        shared_state: Arc<std::sync::Mutex<EngineState>>,
        plugin: P,
    ) -> Result<Self> {
        let size = window.inner_size();
        let surface = instance.create_surface(window)?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                ..Default::default()
            })
            .await?;

        let mut required_features = plugin.required_features();
        #[cfg(not(target_arch = "wasm32"))]
        if adapter
            .features()
            .contains(wgpu::Features::POLYGON_MODE_LINE)
        {
            required_features |= wgpu::Features::POLYGON_MODE_LINE;
        }
        if adapter
            .features()
            .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
        {
            required_features |= wgpu::Features::TEXTURE_COMPRESSION_BC;
        }
        // Zero-copy Spout input imports shared D3D11 textures into Vulkan
        // (rustjay-io's SpoutInputReceiver::receive_gpu).
        if adapter
            .features()
            .contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32)
        {
            required_features |= wgpu::Features::VULKAN_EXTERNAL_MEMORY_WIN32;
        }
        let missing_features = required_features & !adapter.features();
        if !missing_features.is_empty() {
            return Err(anyhow::anyhow!(
                "Selected GPU lacks required features: {missing_features:?}"
            ));
        }

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_features,
                // Textures and buffers as large as this GPU makes them, not
                // the portable 8192 px default: a Syphon or Spout frame is
                // already a texture of the GPU's own size, and a bigger one
                // made here was a validation panic (kovvboj#47).
                required_limits: wgpu::Limits {
                    max_buffer_size: adapter.limits().max_buffer_size,
                    ..wgpu::Limits::default().using_resolution(adapter.limits())
                },
                label: Some("Device"),
                memory_hints: wgpu::MemoryHints::default(),
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            })
            .await?;

        let device = Arc::new(device);
        let queue = Arc::new(queue);

        let surface_caps = surface.get_capabilities(&adapter);
        // Prefer linear Bgra8Unorm over its sRGB sibling: engine content is
        // display-referred, so a linear surface passes it through unchanged. An
        // sRGB surface would re-encode and lift the blacks (vs the GUI preview).
        let surface_format = surface_caps
            .formats
            .iter()
            .copied()
            .find(|f| *f == wgpu::TextureFormat::Bgra8Unorm)
            .or_else(|| {
                surface_caps
                    .formats
                    .iter()
                    .copied()
                    .find(|f| *f == wgpu::TextureFormat::Bgra8UnormSrgb)
            })
            .or_else(|| surface_caps.formats.first().copied())
            .ok_or_else(|| anyhow::anyhow!("No surface formats available"))?;

        let supported_present_modes = surface_caps.present_modes.clone();
        let requested_present_mode = {
            let s = shared_state.lock().unwrap_or_else(|e| e.into_inner());
            s.present_mode
        };
        let present_mode = resolve_present_mode(requested_present_mode, &supported_present_modes);
        let surface_config = wgpu::SurfaceConfiguration {
            // wgpu 30: Auto reproduces the pre-30 behaviour.
            color_space: wgpu::SurfaceColorSpace::Auto,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let (render_width, render_height) = {
            let s = shared_state.lock().unwrap_or_else(|e| e.into_inner());
            (s.resolution.internal_width, s.resolution.internal_height)
        };

        let render_target =
            Texture::create_render_target(&device, render_width, render_height, "Render Target");
        let input_texture = InputTexture::new(Arc::clone(&device), Arc::clone(&queue));
        let second_input_texture = InputTexture::new(Arc::clone(&device), Arc::clone(&queue));

        let blit_pipeline = BlitPipeline::new(&device, surface_format);

        let vertices = Vertex::quad_vertices();
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Vertex Buffer"),
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });

        let blit_bind_group = blit_pipeline.create_bind_group(&device, &render_target.view);

        let mut engine_state = shared_state.lock().unwrap_or_else(|e| e.into_inner());
        let context = rustjay_core::GpuContext {
            instance,
            adapter: &adapter,
            device: &device,
            queue: &queue,
        };
        let mut plugin_renderer = PluginRenderer::new_with_context(plugin, context, &engine_state);
        plugin_renderer.on_engine_ready(&mut engine_state);
        drop(engine_state);

        let previous_frame = if plugin_renderer
            .cached_graph
            .as_ref()
            .map(|g| g.feedback)
            .unwrap_or(false)
        {
            Some(PreviousFrameTexture::new(
                &device,
                render_width,
                render_height,
            ))
        } else {
            None
        };

        Ok(Self {
            instance: instance.clone(),
            adapter,
            device: Arc::clone(&device),
            queue: Arc::clone(&queue),
            surface,
            surface_config,
            window_width: size.width,
            window_height: size.height,
            shared_state,
            plugin_renderer,
            blit_pipeline,
            render_target,
            input_texture,
            second_input_texture,
            second_input_view: None,
            second_input_sampler: None,
            second_input_cached_gen: 0,
            previous_frame,
            vertex_buffer,
            blit_bind_group,
            frame_count: 0,
            fps_last_time: std::time::Instant::now(),
            fps_frame_count: 0,
            fps_current: 0.0,
            next_render_time: std::time::Instant::now(),
            supported_present_modes,
            last_present_mode: requested_present_mode,
            output_manager: OutputManager::new(),
            pending_commands: Vec::new(),
        })
    }

    /// Resize the surface to the given dimensions.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.window_width = width;
            self.window_height = height;
            self.surface_config.width = width;
            self.surface_config.height = height;
            self.surface.configure(&self.device, &self.surface_config);
            log::debug!("Resized to {}x{}", width, height);
        }
    }

    pub fn enqueue_command(&mut self, command_buffer: wgpu::CommandBuffer) {
        self.pending_commands.push(command_buffer);
    }

    /// Recreate the internal render target at a new resolution.
    pub fn resize_render_target(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.render_target.width == width && self.render_target.height == height {
            return;
        }
        self.render_target =
            Texture::create_render_target(&self.device, width, height, "Render Target");
        self.blit_bind_group = self
            .blit_pipeline
            .create_bind_group(&self.device, &self.render_target.view);
        if let Some(ref mut pf) = self.previous_frame {
            *pf = PreviousFrameTexture::new(&self.device, width, height);
        }
        self.plugin_renderer.intermediate_textures.clear();
        self.output_manager.resize_recording(width, height);
        log::info!("Internal render target resized to {}x{}", width, height);
    }

    /// Start NDI output with the given name.
    pub fn start_ndi_output(&mut self, name: &str, include_alpha: bool) -> anyhow::Result<()> {
        self.output_manager.start_ndi(
            name,
            self.render_target.width,
            self.render_target.height,
            include_alpha,
        )?;
        Ok(())
    }

    /// Stop NDI output.
    pub fn stop_ndi_output(&mut self) {
        self.output_manager.stop_ndi();
    }

    /// Start mapped-LED (sACN) output from a `ledmap.json`.
    pub fn start_led_output(
        &mut self,
        map_path: &std::path::Path,
        priority: u8,
    ) -> anyhow::Result<()> {
        self.output_manager.start_led(map_path, priority)
    }

    /// Stop mapped-LED output.
    pub fn stop_led_output(&mut self) {
        self.output_manager.stop_led();
    }

    /// Place the LED layout into a canvas region (move/scale/corner-pin).
    pub fn set_led_placement(&mut self, quad: Option<[[f32; 2]; 4]>) {
        self.output_manager.set_led_placement(quad);
    }

    #[cfg(target_os = "macos")]
    /// Start Syphon output (macOS only).
    pub fn start_syphon_output(&mut self, server_name: &str) -> anyhow::Result<()> {
        self.output_manager.start_syphon(
            server_name,
            Arc::clone(&self.device),
            Arc::clone(&self.queue),
        )?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    /// Stop Syphon output (macOS only).
    pub fn stop_syphon_output(&mut self) {
        self.output_manager.stop_syphon();
    }

    #[cfg(target_os = "windows")]
    /// Start Spout output (Windows only).
    pub fn start_spout_output(&mut self, sender_name: &str) -> anyhow::Result<()> {
        self.output_manager.start_spout(sender_name)?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    /// Stop Spout output (Windows only).
    pub fn stop_spout_output(&mut self) {
        self.output_manager.stop_spout();
    }

    #[cfg(target_os = "linux")]
    /// Start V4L2 output (Linux only).
    pub fn start_v4l2_output(&mut self, device_path: &str) -> anyhow::Result<()> {
        self.output_manager.start_v4l2(
            device_path,
            self.render_target.width,
            self.render_target.height,
        )?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    /// Stop V4L2 output (Linux only).
    pub fn stop_v4l2_output(&mut self) {
        self.output_manager.stop_v4l2();
    }

    /// Start disk recording.
    pub fn start_recording(
        &mut self,
        path: &std::path::Path,
        fps: f32,
        codec: rustjay_core::RecorderCodec,
        audio_device: Option<&str>,
    ) -> anyhow::Result<()> {
        let io_codec = match codec {
            rustjay_core::RecorderCodec::H264 => rustjay_io::RecorderCodec::H264,
            rustjay_core::RecorderCodec::H265 => rustjay_io::RecorderCodec::H265,
            rustjay_core::RecorderCodec::AV1 => rustjay_io::RecorderCodec::AV1,
            rustjay_core::RecorderCodec::ProRes422 => rustjay_io::RecorderCodec::ProRes422,
        };
        self.output_manager.start_recording(
            path,
            self.render_target.width,
            self.render_target.height,
            fps,
            io_codec,
            audio_device,
        )
    }

    /// Stop disk recording.
    pub fn stop_recording(&mut self) {
        self.output_manager.stop_recording();
    }

    /// Whether disk recording is currently active.
    pub fn is_recording(&self) -> bool {
        self.output_manager.is_recording()
    }

    /// When the next frame is allowed to render, per the fixed-cadence
    /// `target_fps` software cap. The event loop sleeps until this instant
    /// (`ControlFlow::WaitUntil`) instead of busy-spinning. It's a fixed
    /// cadence (advanced by `+= interval`), not a drifting `now + interval`,
    /// so it doesn't beat against hardware vsync.
    pub fn next_render_time(&self) -> std::time::Instant {
        self.next_render_time
    }

    /// Render a single frame.
    pub fn render(&mut self, occluded: bool, app_state: &mut P::State) {
        // Reconfigure surface if present_mode changed at runtime.
        {
            let requested = {
                let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                state.present_mode
            };
            // Only re-resolve (and log/reconfigure) when the setting actually
            // changes — otherwise a persisted unsupported mode would warn every
            // frame.
            if requested != self.last_present_mode {
                self.last_present_mode = requested;
                let desired = resolve_present_mode(requested, &self.supported_present_modes);
                if self.surface_config.present_mode != desired {
                    self.surface_config.present_mode = desired;
                    self.surface.configure(&self.device, &self.surface_config);
                    log::info!("Output present_mode changed to {:?}", desired);
                }
            }
        }

        // Frame-rate cap: skip this render if we haven't reached the target interval.
        // Uses a small tolerance to avoid missing frames due to timer jitter on
        // high-refresh displays (e.g. 120 Hz ProMotion) where wake-ups may land
        // a fraction of a millisecond before the exact target time.
        let target_fps = {
            let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            state.target_fps
        };
        let target_interval =
            std::time::Duration::from_micros(1_000_000 / target_fps.max(1) as u64);
        const CAP_TOLERANCE: std::time::Duration = std::time::Duration::from_micros(1_500); // 1.5 ms
        let now = std::time::Instant::now();
        if now + CAP_TOLERANCE < self.next_render_time {
            return;
        }
        // If we've fallen behind by more than one full interval, reset to avoid
        // a burst of catch-up frames.
        if now > self.next_render_time + target_interval {
            self.next_render_time = now + target_interval;
        } else {
            self.next_render_time += target_interval;
        }

        if self.input_texture.binding_view().is_none() {
            self.input_texture.ensure_size(1920, 1080);
        }

        self.sync_second_input();

        let mut engine_state = match self.shared_state.lock() {
            Ok(s) => s,
            Err(e) => e.into_inner(),
        };
        engine_state.second_input_view = self.second_input_view.clone();
        engine_state.second_input_sampler = self.second_input_sampler.clone();
        engine_state.second_input_generation = self.second_input_cached_gen;

        // Plugin prepare hook
        self.plugin_renderer
            .plugin
            .prepare(app_state, &engine_state, &self.device, &self.queue);
        // One-shot flags: clear after the plugin has had a chance to read them.
        engine_state.shift_space_pressed = false;
        engine_state.space_pressed = false;

        // If the plugin's parameter list changed (e.g. ISF hot reload), refresh EngineState.
        if self.plugin_renderer.plugin.parameters_dirty() {
            let new_descs = self.plugin_renderer.plugin.parameters();
            self.plugin_renderer.plugin.clear_parameters_dirty();

            // Preserve current values for params whose ID survives the reload.
            let old_values: std::collections::HashMap<String, f32> = engine_state
                .param_descriptors
                .iter()
                .enumerate()
                .map(|(i, d)| (d.id.clone(), engine_state.custom_param_bases[i]))
                .collect();

            let new_bases: Vec<f32> = new_descs
                .iter()
                .map(|d| old_values.get(&d.id).copied().unwrap_or(d.default))
                .collect();
            let new_osc: Vec<String> = new_descs
                .iter()
                .map(|d| format!("/rustjay/{}/{}", d.category.name().to_lowercase(), d.id))
                .collect();
            engine_state.param_descriptors = std::sync::Arc::new(new_descs);
            engine_state.custom_param_bases = new_bases.clone();
            engine_state.custom_params = new_bases;
            engine_state.param_osc_addresses = new_osc;
        }

        // Apply app-requested param-base restores now that parameters are
        // (re)registered — an app that rebuilt its graph this frame can only set
        // these from the engine side, since `prepare`/`render` hold `&EngineState`.
        let restores: Vec<(String, f32)> = engine_state
            .param_restore
            .lock()
            .map(|mut p| p.drain(..).collect())
            .unwrap_or_default();
        for (id, value) in restores {
            engine_state.set_param_base(&id, value);
        }

        let routing = engine_state
            .audio_routing_restore
            .lock()
            .ok()
            .and_then(|mut r| r.take());
        if let Some(routing) = routing {
            // Migrate the scene's routes into the unified engine (merge, not
            // replace — the `route_<id>` uuids are stable across loads).
            let migrated = routing.to_modulation_engine();
            engine_state.audio_routing = routing;
            engine_state
                .modulation
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .merge(migrated);
        }

        let render_start = std::time::Instant::now();

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Pipeline Encoder"),
            });

        // Drive the root effect through the EffectInstance-aligned render path
        // (slice inputs + explicit target size) — the same API surface any
        // `dyn EffectInstance` (e.g. a mixer) uses. `input_texture` is ensured
        // bound above, so the primary slot is present; feedback, when active, is
        // passed as the second slot. Stack-allocated — no per-frame heap alloc.
        let primary = match (
            self.input_texture.binding_view(),
            self.input_texture.binding_sampler(),
        ) {
            (Some(view), Some(sampler)) => Some(EffectInput {
                view,
                sampler,
                generation: self.input_texture.texture_generation,
                texture: self.input_texture.texture.as_ref().map(|t| &t.texture),
            }),
            _ => None,
        };
        let feedback = self.previous_frame.as_ref().map(|f| EffectInput {
            view: &f.texture.view,
            sampler: &f.texture.sampler,
            generation: 0,
            texture: Some(&f.texture.texture),
        });
        let both;
        let one;
        let inputs: &[EffectInput] = match (primary, feedback) {
            (Some(p), Some(f)) => {
                both = [p, f];
                &both
            }
            (Some(p), None) => {
                one = [p];
                &one
            }
            _ => &[],
        };
        self.plugin_renderer.render_to_view(
            &mut encoder,
            &self.device,
            &self.queue,
            inputs,
            &self.render_target.view,
            (self.render_target.width, self.render_target.height),
            app_state,
            &engine_state,
            &self.vertex_buffer,
        );

        // Copy render target to feedback texture for next frame
        if let Some(ref feedback) = self.previous_frame {
            feedback.copy_from(&mut encoder, &self.render_target.texture);
        }

        // GPU pixel readback for color picker
        let pick_uv = engine_state.pick_request.take();
        let readback_buffer: Option<Arc<wgpu::Buffer>> = pick_uv.map(|uv| {
            let x = (uv[0] * self.render_target.width as f32)
                .clamp(0.0, self.render_target.width as f32 - 1.0) as u32;
            let y = (uv[1] * self.render_target.height as f32)
                .clamp(0.0, self.render_target.height as f32 - 1.0) as u32;
            let aligned_row = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let buffer = Arc::new(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Pixel Pick Readback"),
                size: aligned_row as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }));
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.render_target.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(aligned_row),
                        rows_per_image: Some(1),
                    },
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            buffer
        });

        // Extract HSB values before dropping the lock — needed for the blit pass below.
        let (hsb_hue, hsb_sat, hsb_bri, hsb_enabled) = (
            engine_state.hsb_params.hue_shift,
            engine_state.hsb_params.saturation,
            engine_state.hsb_params.brightness,
            engine_state.color_enabled,
        );

        // engine_state is no longer needed — drop it now so the FPS tracker
        // below can re-lock shared_state without deadlocking (std::sync::Mutex
        // is not reentrant; holding the guard while calling .lock() again hangs).
        drop(engine_state);

        // Acquire the surface texture now — after all GPU commands are encoded but before
        // submit — so the blit can be appended to the same encoder, saving one Metal
        // command buffer allocation and submission per frame.
        let surface_texture = if !occluded {
            match self.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(st)
                | wgpu::CurrentSurfaceTexture::Suboptimal(st) => Some(st),
                err => {
                    log::debug!("Surface unavailable ({:?}), reconfiguring", err);
                    self.surface.configure(&self.device, &self.surface_config);
                    None
                }
            }
        } else {
            None
        };

        // Append blit to the main encoder before the single submit.
        if let Some(ref st) = surface_texture {
            let surface_view = st
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            self.blit_pipeline
                .upload_hsb(&self.queue, hsb_hue, hsb_sat, hsb_bri, hsb_enabled);
            self.blit_pipeline.blit(
                &mut encoder,
                &self.blit_bind_group,
                &surface_view,
                &self.vertex_buffer,
                self.surface_config.format,
            );
        }

        let mut commands = vec![encoder.finish()];
        commands.extend(std::mem::take(&mut self.pending_commands));
        self.queue.submit(commands);

        if let Some(buffer) = readback_buffer {
            // Time-bounded synchronous readback: a pixel pick is a rare per-click
            // event, but we never block indefinitely in case the GPU/driver hangs.
            use std::sync::atomic::{AtomicBool, Ordering};
            let mapped = std::sync::Arc::new(AtomicBool::new(false));
            let mapped_clone = std::sync::Arc::clone(&mapped);
            buffer.slice(..).map_async(wgpu::MapMode::Read, move |_| {
                mapped_clone.store(true, Ordering::SeqCst);
            });
            let start = std::time::Instant::now();
            let timeout = std::time::Duration::from_secs(5);
            while !mapped.load(Ordering::SeqCst) && start.elapsed() < timeout {
                self.device.poll(wgpu::PollType::Poll).ok();
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if mapped.load(Ordering::SeqCst) {
                let color = {
                    let view = buffer
                        .slice(..)
                        .get_mapped_range()
                        .expect("buffer mapped by map_async");
                    let bytes: &[u8] = &view;
                    if bytes.len() >= 4 {
                        // BGRA8: [b, g, r, a]
                        Some([
                            bytes[2] as f32 / 255.0,
                            bytes[1] as f32 / 255.0,
                            bytes[0] as f32 / 255.0,
                        ])
                    } else {
                        None
                    }
                };
                self.shared_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .picked_color = color;
            } else {
                log::warn!("Pixel pick readback timed out after 5s");
            }
            buffer.unmap();
        }

        self.output_manager
            .submit_frame(&self.render_target.texture, &self.device, &self.queue);

        let pre_present = std::time::Instant::now();
        if let Some(st) = surface_texture {
            self.queue.present(st);
        }
        let post_present = std::time::Instant::now();

        self.fps_frame_count += 1;
        let elapsed = self.fps_last_time.elapsed();
        if elapsed.as_secs_f32() >= 0.5 {
            self.fps_current = self.fps_frame_count as f32 / elapsed.as_secs_f32();
            self.fps_frame_count = 0;
            self.fps_last_time = std::time::Instant::now();
            // Off unless asked for: `RUST_LOG=info,fps=debug`. The UI shows this
            // number, but a profiling run has no one watching the UI.
            log::debug!(target: "fps", "{:.1}", self.fps_current);

            if let Ok(state) = self.shared_state.lock()
                && let Ok(mut perf) = state.performance.lock()
            {
                perf.fps = self.fps_current;
                perf.frame_time_ms = if self.fps_current > 0.0 {
                    1000.0 / self.fps_current
                } else {
                    0.0
                };
                perf.gpu_encode_ms =
                    pre_present.duration_since(render_start).as_secs_f32() * 1000.0;
                perf.present_wait_ms =
                    post_present.duration_since(pre_present).as_secs_f32() * 1000.0;
            }
        }

        self.frame_count += 1;
    }

    /// Blit the render target to `dest_view` applying current HSB settings.
    /// Intended for preview textures so the GUI shows the same colour
    /// correction as the main output window.
    pub fn blit_output_to(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        dest_view: &wgpu::TextureView,
    ) {
        let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
        self.blit_pipeline.upload_hsb(
            &self.queue,
            state.hsb_params.hue_shift,
            state.hsb_params.saturation,
            state.hsb_params.brightness,
            state.color_enabled,
        );
        self.blit_pipeline.blit(
            encoder,
            &self.blit_bind_group,
            dest_view,
            &self.vertex_buffer,
            wgpu::TextureFormat::Bgra8Unorm,
        );
    }

    /// Update cached view/sampler for the second input texture.
    /// Only recreates GPU handles when the texture generation changes.
    pub fn sync_second_input(&mut self) {
        let current_gen = self.second_input_texture.texture_generation;
        if self.second_input_cached_gen != current_gen {
            self.second_input_cached_gen = current_gen;
            if let Some(ref tex) = self.second_input_texture.texture {
                self.second_input_view = Some(Arc::new(
                    tex.texture
                        .create_view(&wgpu::TextureViewDescriptor::default()),
                ));
                self.second_input_sampler = Some(Arc::new(self.device.create_sampler(
                    &wgpu::SamplerDescriptor {
                        address_mode_u: wgpu::AddressMode::ClampToEdge,
                        address_mode_v: wgpu::AddressMode::ClampToEdge,
                        address_mode_w: wgpu::AddressMode::ClampToEdge,
                        mag_filter: wgpu::FilterMode::Linear,
                        min_filter: wgpu::FilterMode::Linear,
                        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
                        ..Default::default()
                    },
                )));
            } else {
                self.second_input_view = None;
                self.second_input_sampler = None;
            }
        }
    }

    /// Drain any pending GPU readback operations.
    /// At quit: write the frames still in flight, then finish the recording
    /// and stop every sender (see `OutputManager::shutdown`).
    pub fn shutdown_outputs(&mut self) {
        self.output_manager.drain_readback(&self.device);
        self.output_manager.shutdown();
    }
}
