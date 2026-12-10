use std::{
    sync::Arc,
    time::{Duration, Instant},
};

mod model;
mod probe;
mod profile;
mod source;

use bevy::{
    app::SubApps,
    asset::{AssetPlugin, RenderAssetUsages, UnapprovedPathMode},
    camera::RenderTarget,
    prelude::*,
    render::{
        Render, RenderApp, RenderPlugin,
        erased_render_asset::prepare_erased_assets,
        render_asset::{RenderAssets, prepare_assets},
        renderer::{RenderAdapter, RenderAdapterInfo, RenderDevice, RenderInstance, RenderQueue},
        settings::{RenderCreation, WgpuSettings},
        texture::GpuImage,
    },
    time::TimeUpdateStrategy,
    window::{ExitCondition, WindowPlugin},
};
use rustjay_core::{EffectPlugin, EngineState, GpuContext, RenderHookCtx};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const MAX_PREVIEW_PROBES: usize = 1_000;

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct SpatialUniforms {
    values: [f32; 4],
}

struct SpatialEffect {
    // Bevy SubApps is Send-but-not-Sync; all access stays on rustjay's render thread.
    renderer: Option<std::sync::Mutex<SpatialRenderer>>,
    fixture_count: usize,
    model: Option<model::SpatialModel>,
    profile: profile::Profile,
}

impl Default for SpatialEffect {
    fn default() -> Self {
        Self {
            renderer: None,
            fixture_count: 100,
            model: None,
            profile: profile::Profile::new(),
        }
    }
}

struct SpatialRenderer {
    apps: SubApps,
    target: Handle<Image>,
    source_image: Handle<Image>,
    cube_material: Handle<StandardMaterial>,
    source: source::SourceTexture,
    presenter: source::TexturePresenter,
    probe: probe::ProbeEngine,
    live_generation: Option<u64>,
    last_frame: Instant,
    attempts: u64,
    presented: u64,
}

#[derive(Component)]
struct Spinning;

#[derive(Component)]
struct Fixture {
    start_universe: u16,
    start_channel: u16,
}

#[derive(Component)]
struct SpatialProbe {
    position: Vec3,
    output_index: usize,
}

#[derive(Component)]
struct RadialPulse;

#[derive(Component)]
struct NoiseField;

#[derive(Component)]
struct ProjectedInput;

#[derive(Resource, Default)]
struct ShowClock {
    seconds: f64,
}

#[derive(Resource)]
struct ProbePreview {
    frame: u64,
    colors: Arc<[[f32; 4]]>,
}

#[derive(Resource)]
struct ExternalSource {
    image: Handle<Image>,
    gpu: GpuImage,
}

impl Default for ProbePreview {
    fn default() -> Self {
        Self {
            frame: 0,
            colors: Arc::from(Vec::new()),
        }
    }
}

impl SpatialRenderer {
    fn new(
        context: GpuContext<'_>,
        fixture_count: usize,
        model: Option<model::SpatialModel>,
    ) -> Self {
        let source = source::SourceTexture::new(context.device);
        let presenter = source::TexturePresenter::new(context.device);
        let layout = model
            .as_ref()
            .map(|model| model.layout.clone())
            .unwrap_or_else(|| probe::GeneratedLayout::new(fixture_count));
        let probe = probe::ProbeEngine::new(context.device, layout, &source.view, &source.sampler);
        let render_creation = RenderCreation::manual(
            RenderDevice::new(context.device.clone()),
            RenderQueue::new(context.queue.clone()),
            RenderAdapterInfo::new(context.adapter.get_info()),
            RenderAdapter::new(context.adapter.clone()),
            RenderInstance::new(context.instance.clone()),
        );
        let render_plugin = RenderPlugin {
            render_creation,
            synchronous_pipeline_compilation: true,
            ..default()
        };
        let window_plugin = WindowPlugin {
            primary_window: None,
            exit_condition: ExitCondition::DontExit,
            ..default()
        };

        let mut app = App::new();
        app.add_plugins(
            DefaultPlugins
                .set(window_plugin)
                .set(render_plugin)
                .set(AssetPlugin {
                    unapproved_path_mode: UnapprovedPathMode::Allow,
                    ..default()
                })
                .disable::<bevy::log::LogPlugin>()
                .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>(),
        )
        .add_systems(Startup, report_scene)
        .add_systems(Update, (spin, draw_probe_preview));

        let imported_scene: Option<Handle<WorldAsset>> = model.as_ref().map(|model| {
            let path =
                bevy::asset::AssetPath::from_path_buf(model.path.clone()).with_label("Scene0");
            app.world().resource::<AssetServer>().load(path)
        });

        let (target, source_image) = {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            let mut target =
                Image::new_target_texture(WIDTH, HEIGHT, rustjay_core::working_format(), None);
            target.asset_usage = RenderAssetUsages::RENDER_WORLD;
            target.texture_descriptor.usage |= wgpu::TextureUsages::COPY_SRC;
            let target = images.add(target);
            let mut source_image = Image::new_target_texture(
                source::SIZE,
                source::SIZE,
                rustjay_core::working_format(),
                None,
            );
            source_image.asset_usage = RenderAssetUsages::RENDER_WORLD;
            (target, images.add(source_image))
        };

        let (cube_mesh, ground_mesh, ground_material) = {
            let mut meshes = app.world_mut().resource_mut::<Assets<Mesh>>();
            let cube = meshes.add(Cuboid::new(2.0, 2.0, 2.0));
            let ground = meshes.add(Cuboid::new(10.0, 0.1, 10.0));
            (cube, ground, Color::srgb(0.18, 0.18, 0.2))
        };
        let mut materials = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
        let cube_material = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            base_color_texture: Some(source_image.clone()),
            perceptual_roughness: 0.65,
            unlit: true,
            ..default()
        });
        let ground_material = materials.add(ground_material);

        let mut first_probe = 0;
        for patch in &probe.layout.fixtures {
            app.world_mut().spawn(Fixture {
                start_universe: patch.start_universe,
                start_channel: patch.start_channel,
            });
            for (offset, position) in probe.layout.positions
                [first_probe..first_probe + patch.probe_count]
                .iter()
                .enumerate()
            {
                let output_index = first_probe + offset;
                app.world_mut().spawn((
                    SpatialProbe {
                        position: Vec3::new(position[0], position[1], position[2]),
                        output_index,
                    },
                    Transform::from_xyz(position[0], position[1], position[2]),
                ));
            }
            first_probe += patch.probe_count;
        }
        app.world_mut().spawn(RadialPulse);
        app.world_mut().spawn(NoiseField);
        app.world_mut().spawn(ProjectedInput);
        app.world_mut().insert_resource(ProbePreview::default());
        app.world_mut().init_resource::<ShowClock>();
        {
            let mut configs = app.world_mut().resource_mut::<GizmoConfigStore>();
            let (gizmo_config, _) = configs.config_mut::<DefaultGizmoConfigGroup>();
            gizmo_config.depth_bias = -1.0;
            gizmo_config.enabled = std::env::var("SPATIAL_PROBE_PREVIEW").as_deref() != Ok("0");
        }

        let ground_y = if model.is_some() { -2.1 } else { -1.05 };
        if let Some(scene) = imported_scene {
            app.world_mut().spawn(WorldAssetRoot(scene));
        } else {
            app.world_mut().spawn((
                Mesh3d(cube_mesh),
                MeshMaterial3d(cube_material.clone()),
                Transform::from_xyz(0.0, 0.0, 0.0),
                Spinning,
            ));
        }
        app.world_mut().spawn((
            Mesh3d(ground_mesh),
            MeshMaterial3d(ground_material),
            Transform::from_xyz(0.0, ground_y, 0.0),
        ));
        app.world_mut()
            .spawn((PointLight::default(), Transform::from_xyz(4.0, 6.0, 4.0)));
        app.world_mut().spawn((
            Camera3d::default(),
            Camera {
                clear_color: Color::srgb(0.015, 0.02, 0.035).into(),
                ..default()
            },
            RenderTarget::Image(target.clone().into()),
            Transform::from_xyz(5.0, 4.0, 7.0).looking_at(Vec3::ZERO, Vec3::Y),
        ));

        app.finish();
        app.cleanup();
        app.get_sub_app_mut(RenderApp)
            .expect("Bevy RenderApp")
            .insert_resource(ExternalSource {
                image: source_image.clone(),
                gpu: source.gpu_image(),
            })
            .add_systems(
                Render,
                bind_external_source
                    .after(prepare_assets::<GpuImage>)
                    .before(prepare_erased_assets::<MeshMaterial3d<StandardMaterial>>),
            );
        log::info!("Rustjay source texture shared with Bevy material and volumetric probe input");
        Self {
            apps: std::mem::take(app.sub_apps_mut()),
            target,
            source_image,
            cube_material,
            source,
            presenter,
            probe,
            live_generation: None,
            last_frame: Instant::now(),
            attempts: 0,
            presented: 0,
        }
    }

    fn invalidate_source_material(&mut self) {
        self.apps
            .main
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .get_mut(&self.cube_material);
    }

    fn bind_live_input(&mut self, device: &wgpu::Device, input: rustjay_core::EffectInput<'_>) {
        let Some(texture) = input.texture else {
            return;
        };
        if self.live_generation == Some(input.generation) {
            return;
        }
        self.probe.set_source(device, input.view, input.sampler);
        let gpu = source::external_gpu_image(texture, input.view, input.sampler);
        if let Some(mut image) = self
            .apps
            .main
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(&self.source_image)
        {
            image.texture_descriptor.size = texture.size();
            image.texture_descriptor.format = texture.format();
            image.texture_descriptor.usage = texture.usage();
        }
        self.apps
            .sub_apps
            .get_mut(&bevy::app::AppLabel::intern(&RenderApp))
            .expect("Bevy RenderApp")
            .world_mut()
            .resource_mut::<ExternalSource>()
            .gpu = gpu;
        self.invalidate_source_material();
        self.live_generation = Some(input.generation);
        log::info!(
            "Live rustjay input bound to Spatial Scene: {}x{}, generation {}",
            texture.width(),
            texture.height(),
            input.generation
        );
    }

    fn restore_fallback(&mut self) {
        if let Some(mut image) = self
            .apps
            .main
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(&self.source_image)
        {
            image.texture_descriptor.size = self.source.texture.size();
            image.texture_descriptor.format = self.source.texture.format();
            image.texture_descriptor.usage = self.source.texture.usage();
        }
        self.apps
            .sub_apps
            .get_mut(&bevy::app::AppLabel::intern(&RenderApp))
            .expect("Bevy RenderApp")
            .world_mut()
            .resource_mut::<ExternalSource>()
            .gpu = self.source.gpu_image();
        self.invalidate_source_material();
        log::info!("Spatial input stopped; restored generated fallback");
    }

    fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        show_time_seconds: f64,
    ) -> (f32, f32) {
        let now = Instant::now();
        let delta = now
            .duration_since(self.last_frame)
            .min(Duration::from_millis(100));
        self.last_frame = now;
        *self
            .apps
            .main
            .world_mut()
            .resource_mut::<TimeUpdateStrategy>() = TimeUpdateStrategy::ManualDuration(delta);
        self.apps
            .main
            .world_mut()
            .resource_mut::<ShowClock>()
            .seconds = show_time_seconds;
        let bevy_started = Instant::now();
        self.apps.update();
        let bevy_ms = bevy_started.elapsed().as_secs_f32() * 1000.0;
        let probe_started = Instant::now();
        self.probe.update(device, queue, show_time_seconds as f32);
        let mut preview = self.apps.main.world_mut().resource_mut::<ProbePreview>();
        if preview.frame != self.probe.completed_frame() {
            preview.frame = self.probe.completed_frame();
            preview.colors = Arc::clone(self.probe.latest_colors());
        }
        let probe_ms = probe_started.elapsed().as_secs_f32() * 1000.0;
        (bevy_ms, probe_ms)
    }
}

fn bind_external_source(source: Res<ExternalSource>, mut images: ResMut<RenderAssets<GpuImage>>) {
    let expected = source.gpu.texture.id();
    if images
        .get(source.image.id())
        .is_none_or(|image| image.texture.id() != expected)
    {
        images.insert(source.image.id(), source.gpu.clone());
    }
}

fn report_scene(fixtures: Query<&Fixture>, probes: Query<&SpatialProbe>) {
    let first_patch = fixtures.iter().next().map(|fixture| {
        format!(
            "universe {} channel {}",
            fixture.start_universe, fixture.start_channel
        )
    });
    let first_position = probes.iter().next().map(|probe| probe.position);
    log::info!(
        "Spatial scene: {} fixtures, {} probes, first patch {}, first probe {:?}",
        fixtures.iter().count(),
        probes.iter().count(),
        first_patch.as_deref().unwrap_or("none"),
        first_position
    );
}

fn spin(clock: Res<ShowClock>, mut objects: Query<&mut Transform, With<Spinning>>) {
    let time = clock.seconds as f32;
    for mut transform in &mut objects {
        transform.rotation = Quat::from_rotation_y(time * 0.6) * Quat::from_rotation_x(time * 0.25);
    }
}

fn draw_probe_preview(
    preview: Res<ProbePreview>,
    probes: Query<&SpatialProbe>,
    mut gizmos: Gizmos,
) {
    if preview.colors.is_empty() {
        return;
    }
    let stride = preview.colors.len().div_ceil(MAX_PREVIEW_PROBES);
    for probe in &probes {
        let index = probe.output_index;
        if !index.is_multiple_of(stride) {
            continue;
        }
        let rgba = preview.colors[index];
        let color = Color::linear_rgba(rgba[0], rgba[1], rgba[2], 1.0);
        let p = probe.position;
        let radius = 0.035;
        gizmos.line(p - Vec3::X * radius, p + Vec3::X * radius, color);
        gizmos.line(p - Vec3::Y * radius, p + Vec3::Y * radius, color);
        gizmos.line(p - Vec3::Z * radius, p + Vec3::Z * radius, color);
    }
}

impl EffectPlugin for SpatialEffect {
    type State = ();
    type Uniforms = SpatialUniforms;

    fn app_name(&self) -> &str {
        "spatial"
    }

    fn required_features(&self) -> wgpu::Features {
        WgpuSettings::default().features
    }

    fn init_with_context(&mut self, context: GpuContext<'_>) {
        self.renderer = Some(std::sync::Mutex::new(SpatialRenderer::new(
            context,
            self.fixture_count,
            self.model.take(),
        )));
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
            let probe_profile = renderer.probe.profile();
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
        let mut renderer = renderer.lock().unwrap_or_else(|e| e.into_inner());
        renderer.attempts += 1;
        if ctx.engine_state.input.is_active && std::env::var_os("SPATIAL_GENERATED").is_none() {
            if let Some(input) = ctx.input {
                renderer.bind_live_input(ctx.device, input);
            }
        } else {
            renderer.source.render(
                ctx.encoder,
                ctx.queue,
                ctx.engine_state.show_time_seconds as f32,
            );
            if renderer.live_generation.take().is_some() {
                let view = renderer.source.view.clone();
                let sampler = renderer.source.sampler.clone();
                renderer.probe.set_source(ctx.device, &view, &sampler);
                renderer.restore_fallback();
            }
        }
        let Some(render_app) = renderer
            .apps
            .sub_apps
            .get(&bevy::app::AppLabel::intern(&RenderApp))
        else {
            if renderer.attempts == 60 {
                log::warn!("Spatial handoff cannot find Bevy RenderApp");
            }
            return false;
        };
        let gpu_images = render_app.world().resource::<RenderAssets<GpuImage>>();
        let Some(camera) = gpu_images.get(&renderer.target) else {
            if renderer.attempts == 60 {
                log::warn!(
                    "Spatial handoff cannot find target GpuImage ({} images available)",
                    gpu_images.iter().count()
                );
            }
            return false;
        };
        let source = if std::env::var_os("SPATIAL_SHOW_INPUT").is_some() {
            &render_app.world().resource::<ExternalSource>().gpu
        } else {
            camera
        };
        renderer.presenter.render(
            ctx.device,
            ctx.encoder,
            ctx.target_view,
            source,
            ctx.vertex_buffer,
        );
        renderer.presented += 1;
        if renderer.presented == 1 {
            log::info!("Bevy camera rendered directly to rustjay target");
        }
        true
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
        .map(model::SpatialModel::load)
        .transpose()?;
    rustjay_engine::run(SpatialEffect {
        fixture_count,
        model,
        ..Default::default()
    })
}
