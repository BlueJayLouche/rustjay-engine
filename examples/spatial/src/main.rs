//! Embedded-Bevy Spatial Scene example: a thin host for `rustjay-spatial`,
//! configured from `SPATIAL_*` environment variables (see README.md).

mod profile;

use rustjay_core::{EffectPlugin, EngineState, GpuContext, RenderHookCtx};
use rustjay_spatial::{Dest, SceneOptions, SpatialScene, model::SpatialModel, probe::ProbeOptions};

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct SpatialUniforms {
    values: [f32; 4],
}

struct SpatialEffect {
    // Bevy SubApps is Send-but-not-Sync; all access stays on rustjay's render thread.
    renderer: Option<std::sync::Mutex<SpatialScene>>,
    fixture_count: usize,
    model: Option<SpatialModel>,
    options: SceneOptions,
    profile: profile::Profile,
}

impl Default for SpatialEffect {
    fn default() -> Self {
        Self {
            renderer: None,
            fixture_count: 100,
            model: None,
            options: SceneOptions::default(),
            profile: profile::Profile::new(),
        }
    }
}

impl EffectPlugin for SpatialEffect {
    type State = ();
    type Uniforms = SpatialUniforms;

    fn app_name(&self) -> &str {
        "spatial"
    }

    fn required_features(&self) -> wgpu::Features {
        rustjay_spatial::required_features()
    }

    fn init_with_context(&mut self, context: GpuContext<'_>) {
        // ponytail: the plugin hook cannot return an error, and a demo with no
        // scene has nothing to show, so a bad DMX destination stops it here.
        let scene = SpatialScene::new(
            context,
            self.fixture_count,
            self.model.take(),
            self.options.clone(),
        )
        .expect("spatial scene");
        self.renderer = Some(std::sync::Mutex::new(scene));
    }

    fn on_engine_ready(&mut self, engine: &mut EngineState) {
        // Generated content never reads the camera, so do not open the one the
        // engine remembers from an earlier run: it lit the camera for nothing.
        if std::env::var_os("SPATIAL_GENERATED").is_some() {
            engine.startup_webcam_device = None;
        } else if let Ok(device) = std::env::var("SPATIAL_WEBCAM") {
            engine.startup_webcam_device = Some(
                device
                    .parse()
                    .expect("SPATIAL_WEBCAM must be a numeric device index"),
            );
        }
    }

    fn prepare(
        &mut self,
        _app_state: &mut (),
        engine: &EngineState,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) {
        if let Some(renderer) = &mut self.renderer {
            let renderer = renderer.get_mut().unwrap_or_else(|e| e.into_inner());
            let (bevy_ms, probe_ms) = renderer.update(device, queue, engine.show_time_seconds);
            let probe_profile = renderer.probes().profile();
            let (fps, frame_ms) = {
                let metrics = engine.performance.lock().unwrap_or_else(|e| e.into_inner());
                (metrics.fps, metrics.frame_time_ms)
            };
            self.profile
                .record(fps, frame_ms, bevy_ms, probe_ms, probe_profile);
        }
    }

    fn shader_source(&self) -> &'static str {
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
        "#
    }

    fn build_uniforms(&self, _state: &(), _engine: &EngineState) -> SpatialUniforms {
        SpatialUniforms { values: [0.0; 4] }
    }

    fn render(&mut self, ctx: &mut RenderHookCtx<'_>, _app_state: &mut ()) -> bool {
        let Some(renderer) = &self.renderer else {
            return false;
        };
        let mut scene = renderer.lock().unwrap_or_else(|e| e.into_inner());
        if ctx.engine_state.input.is_active && std::env::var_os("SPATIAL_GENERATED").is_none() {
            if let Some(input) = ctx.input {
                scene.bind_live_input(ctx.device, input);
                // A host binds each surface to its own picture; this one shows
                // the whole input on every surface.
                let surfaces: Vec<String> = scene.surfaces().map(str::to_owned).collect();
                for surface in surfaces {
                    scene.bind_surface(&surface, Some(input), [0.0, 0.0, 1.0, 1.0]);
                }
                // And every virtual projector throws it; with SPATIAL_PROJECTORS
                // set, the LEDs take the projectors' light instead.
                let projectors: Vec<String> = scene.projectors().map(str::to_owned).collect();
                for projector in projectors {
                    scene.bind_projector(ctx.device, &projector, Some(input));
                }
                scene.use_projectors(std::env::var_os("SPATIAL_PROJECTORS").is_some());
            }
        } else {
            scene.show_fallback(
                ctx.device,
                ctx.encoder,
                ctx.queue,
                ctx.engine_state.show_time_seconds as f32,
            );
        }
        scene.present(
            ctx.device,
            ctx.encoder,
            ctx.target_view,
            ctx.vertex_buffer,
            std::env::var_os("SPATIAL_SHOW_INPUT").is_some(),
        )
    }
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_default_env()
        .filter_module("wgpu_hal::metal", log::LevelFilter::Warn)
        .filter_module("naga", log::LevelFilter::Warn)
        .filter_module("wgpu_core", log::LevelFilter::Warn)
        .filter_module("winit", log::LevelFilter::Warn)
        .init();
    let fixture_count = match std::env::var("SPATIAL_FIXTURES") {
        Ok(value) => value.parse::<usize>()?,
        Err(_) => 100,
    };
    if fixture_count == 0 {
        anyhow::bail!("SPATIAL_FIXTURES must be greater than zero");
    }
    let model = std::env::var("SPATIAL_MODEL")
        .ok()
        .map(SpatialModel::load)
        .transpose()?;
    let options = SceneOptions {
        probes: ProbeOptions {
            artnet: destination("SPATIAL_ARTNET_IP", "broadcast", Dest::Broadcast)?,
            sacn: destination("SPATIAL_SACN_IP", "multicast", Dest::Multicast)?,
            projected_only: std::env::var("SPATIAL_CONTENT").as_deref() == Ok("projected"),
        },
        probe_preview: std::env::var("SPATIAL_PROBE_PREVIEW").as_deref() != Ok("0"),
        // Every projector the model places.
        projectors: model
            .iter()
            .flat_map(|m| &m.projectors)
            .map(|p| p.name.clone())
            .collect(),
        ..SceneOptions::default()
    };
    rustjay_engine::run(SpatialEffect {
        fixture_count,
        model,
        options,
        ..Default::default()
    })
}

/// A DMX destination from `var`: an IPv4 address, or `keyword` for `fallback`.
/// Unset sends nothing.
fn destination(var: &str, keyword: &str, fallback: Dest) -> anyhow::Result<Option<Dest>> {
    let Ok(address) = std::env::var(var) else {
        return Ok(None);
    };
    if address.eq_ignore_ascii_case(keyword) {
        return Ok(Some(fallback));
    }
    let ip = address.parse().map_err(|_| {
        anyhow::anyhow!("{var} must be an IPv4 address or `{keyword}`, not {address:?}")
    })?;
    Ok(Some(Dest::Unicast(ip)))
}
