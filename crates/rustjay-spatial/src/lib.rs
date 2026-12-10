//! Spatial Scenes for rustjay-engine: a three-dimensional arrangement of
//! content, geometry, cameras and LED fixtures (`CONTEXT.md`, ADR 0001).
//!
//! Bevy runs embedded on rustjay's own wgpu instance, adapter, device and queue,
//! without its window or pipelined-rendering plugins; rustjay keeps the event
//! loop, the Show Clock, and the outputs. A [`SpatialScene`] renders its camera
//! into a target the host presents, and evaluates a colour at every fixture
//! pixel (a Spatial Probe) for DMX.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub mod model;
pub mod probe;
pub mod source;

pub use rustjay_lighting::Dest;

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
use rustjay_core::{EffectInput, GpuContext};

const MAX_PREVIEW_PROBES: usize = 1_000;

/// A running Spatial Scene: an embedded Bevy world rendering into a target the
/// host presents, and a probe engine evaluating every fixture pixel for DMX.
///
/// Bevy's `SubApps` is `Send` but not `Sync`; keep every call on the render
/// thread, as rustjay's plugin hooks already do.
pub struct SpatialScene {
    apps: SubApps,
    camera: Entity,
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

impl SpatialScene {
    /// Build the scene on the host's GPU. With a `model`, its glTF scene and LED
    /// bars; without one, `fixture_count` generated fixtures around a cube.
    pub fn new(
        context: GpuContext<'_>,
        fixture_count: usize,
        model: Option<model::SpatialModel>,
        options: SceneOptions,
    ) -> anyhow::Result<Self> {
        let source = source::SourceTexture::new(context.device);
        let presenter = source::TexturePresenter::new(context.device);
        let layout = model
            .as_ref()
            .map(|model| model.layout.clone())
            .unwrap_or_else(|| probe::GeneratedLayout::new(fixture_count));
        let probe = probe::ProbeEngine::new(
            context.device,
            layout,
            &source.view,
            &source.sampler,
            options.probes,
        )?;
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
                Image::new_target_texture(options.size[0], options.size[1], rustjay_core::working_format(), None);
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
            gizmo_config.enabled = options.probe_preview;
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
        let camera = app.world_mut().spawn((
            Camera3d::default(),
            Camera {
                clear_color: Color::srgb(0.015, 0.02, 0.035).into(),
                ..default()
            },
            RenderTarget::Image(target.clone().into()),
            Transform::from_xyz(5.0, 4.0, 7.0).looking_at(Vec3::ZERO, Vec3::Y),
        )).id();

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
        Ok(Self {
            apps: std::mem::take(app.sub_apps_mut()),
            camera,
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
        })
    }

    fn invalidate_source_material(&mut self) {
        self.apps
            .main
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .get_mut(&self.cube_material);
    }

    /// Feed a live rustjay texture to the scene: the material that shows it,
    /// and the probes as Projected Volumetric Input. Cheap to call every frame;
    /// it only rebinds when the input's generation changes.
    pub fn bind_live_input(&mut self, device: &wgpu::Device, input: EffectInput<'_>) {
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

    /// Step Bevy and the probes at the Show Clock's time. Returns how long each
    /// took, in milliseconds: (Bevy, probes).
    pub fn update(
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

    /// No live input this frame: draw the generated source instead, and if a
    /// live input was bound until now, hand the material and probes back to it.
    pub fn show_fallback(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        show_time_seconds: f32,
    ) {
        self.source.render(encoder, queue, show_time_seconds);
        if self.live_generation.take().is_some() {
            let view = self.source.view.clone();
            let sampler = self.source.sampler.clone();
            self.probe.set_source(device, &view, &sampler);
            self.restore_fallback();
        }
    }

    /// Draw the scene's camera into `target`, or, with `show_input`, the bound
    /// input itself (a routing diagnostic). False until Bevy has prepared its
    /// target, which takes a frame or two.
    pub fn present(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        vertex_buffer: &wgpu::Buffer,
        show_input: bool,
    ) -> bool {
        self.attempts += 1;
        let Some(render_app) = self
            .apps
            .sub_apps
            .get(&bevy::app::AppLabel::intern(&RenderApp))
        else {
            if self.attempts == 60 {
                log::warn!("Spatial handoff cannot find Bevy RenderApp");
            }
            return false;
        };
        let gpu_images = render_app.world().resource::<RenderAssets<GpuImage>>();
        let Some(camera) = gpu_images.get(&self.target) else {
            if self.attempts == 60 {
                log::warn!(
                    "Spatial handoff cannot find target GpuImage ({} images available)",
                    gpu_images.iter().count()
                );
            }
            return false;
        };
        let source = if show_input {
            &render_app.world().resource::<ExternalSource>().gpu
        } else {
            camera
        };
        self.presenter.render(device, encoder, target, source, vertex_buffer);
        self.presented += 1;
        if self.presented == 1 {
            log::info!("Bevy camera rendered directly to rustjay target");
        }
        true
    }

    /// Point the scene's camera from `eye` at `target`, in Spatial Coordinates
    /// (metres, Y up). Plain arrays, so a host needs no Bevy types to orbit it.
    pub fn look_at(&mut self, eye: [f32; 3], target: [f32; 3]) {
        if let Some(mut transform) = self.apps.main.world_mut().get_mut::<Transform>(self.camera) {
            *transform = Transform::from_translation(Vec3::from(eye))
                .looking_at(Vec3::from(target), Vec3::Y);
        }
    }

    /// Change where the probes' DMX goes and what they evaluate, while running.
    /// A destination that fails leaves the previous ones sending.
    pub fn set_probe_options(&mut self, options: probe::ProbeOptions) -> anyhow::Result<()> {
        self.probe.set_options(options)
    }

    /// Show or hide the coloured mark at each probe.
    pub fn set_probe_preview(&mut self, on: bool) {
        let mut configs = self.apps.main.world_mut().resource_mut::<GizmoConfigStore>();
        configs.config_mut::<DefaultGizmoConfigGroup>().0.enabled = on;
    }

    /// The probe engine: its layout, latest colours and timings.
    pub fn probes(&self) -> &probe::ProbeEngine {
        &self.probe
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

/// The wgpu features the embedded Bevy renderer needs; a host returns them
/// from `EffectPlugin::required_features`.
pub fn required_features() -> wgpu::Features {
    WgpuSettings::default().features
}

/// How a [`SpatialScene`] is set up.
#[derive(Debug, Clone)]
pub struct SceneOptions {
    /// What the probes evaluate, and where their DMX goes (nowhere by default).
    pub probes: probe::ProbeOptions,
    /// Draw a mark at each probe in its evaluated colour, at most 1,000 of them.
    pub probe_preview: bool,
    /// The camera's render size, in pixels. Render what is shown: a host
    /// showing a 720p view should not pay for a 1080p render.
    pub size: [u32; 2],
}

impl Default for SceneOptions {
    fn default() -> Self {
        Self {
            probes: probe::ProbeOptions::default(),
            probe_preview: true,
            size: [1920, 1080],
        }
    }
}
