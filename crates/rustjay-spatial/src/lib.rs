//! Spatial Scenes for rustjay-engine: a three-dimensional arrangement of
//! content, geometry, cameras and LED fixtures (`CONTEXT.md`, ADR 0001).
//!
//! Bevy runs embedded on rustjay's own wgpu instance, adapter, device and queue,
//! without its window or pipelined-rendering plugins; rustjay keeps the event
//! loop, the Show Clock, and the outputs. A [`SpatialScene`] renders its camera
//! into a target the host presents, and evaluates a colour at every fixture
//! pixel (a Spatial Probe) for DMX.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

pub mod model;
pub mod probe;
mod projector;
pub mod source;

pub use projector::ProjectorAdjust;

pub use rustjay_lighting::Dest;

use bevy::{
    app::SubApps,
    asset::{AssetPlugin, RenderAssetUsages, UnapprovedPathMode},
    camera::RenderTarget,
    math::Affine2,
    prelude::*,
    render::{
        Render, RenderApp, RenderPlugin,
        erased_render_asset::prepare_erased_assets,
        render_asset::{RenderAssets, prepare_assets},
        render_resource::PipelineCache,
        renderer::{RenderAdapter, RenderAdapterInfo, RenderDevice, RenderInstance, RenderQueue},
        settings::{RenderCreation, WgpuSettings},
        texture::GpuImage,
    },
    time::TimeUpdateStrategy,
    window::{ExitCondition, WindowPlugin},
    world_serialization::WorldInstance,
};
use rustjay_core::{EffectInput, GpuContext};

const MAX_PREVIEW_PROBES: usize = 1_000;
/// What a surface shows with nothing bound to it.
const BLANK_SURFACE: Color = Color::srgb(0.05, 0.05, 0.06);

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
    input_crop: [f32; 4],
    surfaces: Vec<Surface>,
    projectors: Vec<projector::Projector>,
    /// The model's own projectors, for placing renamed ones.
    model_projectors: Vec<model::ProjectorSpec>,
    source: source::SourceTexture,
    presenter: source::TexturePresenter,
    probe: probe::ProbeEngine,
    live_generation: Option<u64>,
    last_frame: Instant,
    attempts: u64,
    presented: u64,
    /// The model's scene and the entity it spawns under, while it loads.
    model_scene: Option<(Handle<WorldAsset>, Entity)>,
    /// Steps in a row, with the model in place, that compiled no pipeline.
    settled: u32,
}

#[derive(Component)]
struct Spinning;

/// A model surface: the material its meshes draw with, and what is bound to it.
struct Surface {
    name: String,
    image: Handle<Image>,
    material: Handle<StandardMaterial>,
    /// The bound input's generation and crop; `None` while it shows blank.
    bound: Option<(u64, [f32; 4])>,
}

/// Each surface's material, by surface name, for `link_surfaces`.
#[derive(Resource)]
struct SurfaceMaterials(HashMap<String, Handle<StandardMaterial>>);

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

/// Host textures Bevy draws in place of images it prepared itself, by image.
#[derive(Resource)]
struct ExternalImages(HashMap<AssetId<Image>, GpuImage>);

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
        .add_systems(Update, (spin, draw_probe_preview, link_surfaces));
        projector::setup(&mut app);

        let imported_scene: Option<Handle<WorldAsset>> = model.as_ref().map(|model| {
            let path =
                bevy::asset::AssetPath::from_path_buf(model.path.clone()).with_label("Scene0");
            app.world().resource::<AssetServer>().load(path)
        });

        let surface_names = model
            .as_ref()
            .map(|m| m.surfaces.clone())
            .unwrap_or_default();
        let (target, source_image, surface_images) = {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            let mut target = Image::new_target_texture(
                options.size[0],
                options.size[1],
                rustjay_core::working_format(),
                None,
            );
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
            // Stand-ins: the host's texture replaces each in the render world
            // (`bind_external_images`). Resized to match it, Bevy must not copy
            // the stand-in over, as it can't be copied from (no COPY_SRC).
            source_image.copy_on_resize = false;
            // A stand-in per surface, swapped for the host's texture on bind.
            let surface_images: Vec<_> = surface_names
                .iter()
                .map(|_| {
                    let mut image =
                        Image::new_target_texture(1, 1, rustjay_core::working_format(), None);
                    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
                    image.copy_on_resize = false;
                    images.add(image)
                })
                .collect();
            (target, images.add(source_image), surface_images)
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
        let surfaces: Vec<Surface> = surface_names
            .into_iter()
            .zip(surface_images)
            .map(|(name, image)| Surface {
                name,
                image,
                material: materials.add(StandardMaterial {
                    base_color: BLANK_SURFACE,
                    unlit: true,
                    double_sided: true,
                    cull_mode: None,
                    ..default()
                }),
                bound: None,
            })
            .collect();
        let projectors: Vec<projector::Projector> = projector::chosen(
            model.iter().flat_map(|m| m.projectors.clone()).collect(),
            &options.projectors,
        )
        .into_iter()
        .map(|spec| {
            let mut image = Image::new_target_texture(1, 1, rustjay_core::working_format(), None);
            image.asset_usage = RenderAssetUsages::RENDER_WORLD;
            image.copy_on_resize = false;
            let image = app.world_mut().resource_mut::<Assets<Image>>().add(image);
            let mut p = projector::Projector {
                spec,
                adjust: ProjectorAdjust::default(),
                aspect: projector::DEFAULT_ASPECT,
                image: image.clone(),
                material: Handle::default(),
                generation: None,
            };
            p.material = app
                .world_mut()
                .resource_mut::<Assets<projector::ProjectorLight>>()
                .add(projector::ProjectorLight {
                    params: p.uniform(),
                    image,
                });
            p
        })
        .collect();
        app.insert_resource(projector::ProjectorLights(
            projectors.iter().map(|p| p.material.clone()).collect(),
        ));
        app.insert_resource(projector::ProjectorFrusta(
            projectors.iter().map(projector::outline).collect(),
        ));
        app.insert_resource(SurfaceMaterials(
            surfaces
                .iter()
                .map(|s| (s.name.clone(), s.material.clone()))
                .collect(),
        ));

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
        let model_scene = imported_scene.map(|scene| {
            let root = app.world_mut().spawn(WorldAssetRoot(scene.clone())).id();
            (scene, root)
        });
        if model_scene.is_none() {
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
        let camera = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Camera {
                    clear_color: Color::srgb(0.015, 0.02, 0.035).into(),
                    ..default()
                },
                RenderTarget::Image(target.clone().into()),
                Transform::from_xyz(5.0, 4.0, 7.0).looking_at(Vec3::ZERO, Vec3::Y),
            ))
            .id();

        app.finish();
        app.cleanup();
        app.get_sub_app_mut(RenderApp)
            .expect("Bevy RenderApp")
            .insert_resource(ExternalImages(HashMap::from([(
                source_image.id(),
                source.gpu_image(),
            )])))
            .add_systems(
                Render,
                bind_external_images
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
            input_crop: probe::FULL_CROP,
            surfaces,
            projectors,
            model_projectors: model.iter().flat_map(|m| m.projectors.clone()).collect(),
            source,
            presenter,
            probe,
            live_generation: None,
            last_frame: Instant::now(),
            attempts: 0,
            presented: 0,
            model_scene,
            settled: 0,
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
        self.swap_image(self.source_image.id(), gpu);
        self.invalidate_source_material();
        self.live_generation = Some(input.generation);
        log::info!(
            "Live rustjay input bound to Spatial Scene: {}x{}, generation {}",
            texture.width(),
            texture.height(),
            input.generation
        );
    }

    /// Draw `gpu` wherever `image` is drawn, with the image asset's descriptor
    /// matched to it. `bind_external_images` makes the swap in the render world.
    fn swap_image(&mut self, image: AssetId<Image>, gpu: GpuImage) {
        if let Some(mut asset) = self
            .apps
            .main
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .get_mut(image)
        {
            asset.texture_descriptor.size = gpu.texture_descriptor.size;
            asset.texture_descriptor.format = gpu.texture_descriptor.format;
            asset.texture_descriptor.usage = gpu.texture_descriptor.usage;
        }
        self.apps
            .sub_apps
            .get_mut(&bevy::app::AppLabel::intern(&RenderApp))
            .expect("Bevy RenderApp")
            .world_mut()
            .resource_mut::<ExternalImages>()
            .0
            .insert(image, gpu);
    }

    /// The model's surfaces, by name: `SURFACE_<name>` nodes in the glTF.
    pub fn surfaces(&self) -> impl Iterator<Item = &str> {
        self.surfaces.iter().map(|s| s.name.as_str())
    }

    /// Show `input` on the model's `SURFACE_<name>` meshes, cropped to
    /// `uv_crop` (`[u0, v0, u1, v1]` of the input, 0 to 1 from the top left),
    /// through the meshes' own UVs. `None` shows them blank. Cheap to call
    /// every frame: it only rebinds on a new input generation or crop. A name
    /// the model has no surface for does nothing.
    pub fn bind_surface(&mut self, name: &str, input: Option<EffectInput<'_>>, uv_crop: [f32; 4]) {
        let Some(index) = self.surfaces.iter().position(|s| s.name == name) else {
            return;
        };
        let input = input.and_then(|input| Some((input.texture?, input)));
        let wanted = input.as_ref().map(|(_, input)| (input.generation, uv_crop));
        if self.surfaces[index].bound == wanted {
            return;
        }
        let (image, material) = {
            let surface = &self.surfaces[index];
            (surface.image.clone(), surface.material.clone())
        };
        if let Some((texture, input)) = &input
            && self.surfaces[index].bound.map(|(generation, _)| generation)
                != Some(input.generation)
        {
            let gpu = source::external_gpu_image(texture, input.view, input.sampler);
            self.swap_image(image.id(), gpu);
        }
        if let Some(mut m) = self
            .apps
            .main
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .get_mut(&material)
        {
            m.base_color = if input.is_some() {
                Color::WHITE
            } else {
                BLANK_SURFACE
            };
            m.base_color_texture = input.is_some().then_some(image);
            m.uv_transform = crop_transform(uv_crop);
        }
        self.surfaces[index].bound = wanted;
    }

    /// The virtual projectors, by name: those the host chose
    /// ([`SceneOptions::projectors`]), in its order.
    pub fn projectors(&self) -> impl Iterator<Item = &str> {
        self.projectors.iter().map(|p| p.spec.name.as_str())
    }

    /// The point of projector `name`'s picture that lands on `point` (world
    /// metres), as its probes sample it: `[u, v]`, top-left `[0, 0]`. `None`
    /// behind it, outside its beam, or for a name not in the scene. With
    /// [`Self::use_projectors`] on, a probe inside one lit beam shows that
    /// picture there, so a host can flatten the set to the picture.
    pub fn projector_uv(&self, name: &str, point: [f32; 3]) -> Option<[f32; 2]> {
        let p = self.projectors.iter().find(|p| p.spec.name == name)?;
        p.picture_uv(Vec3::from(point)).map(|uv| uv.to_array())
    }

    /// Rename the virtual projectors to `names`, in place: each is placed by
    /// its new name as [`SceneOptions::projectors`] would place it. No Bevy
    /// rebuild, no pipeline compile, so a host can follow a name as it is
    /// typed. Pictures and nudges stay with their position, which is what a
    /// typed rename wants; after a reorder, rebind by name
    /// ([`Self::bind_projector`], [`Self::adjust_projector`]), and a picture
    /// rebinds only if its generation differs, so generations must be unique
    /// across inputs. `false` when the set itself changed (one added or
    /// removed, or two now share a name): that needs a new scene.
    pub fn rename_projectors(&mut self, names: &[String]) -> bool {
        let Some(specs) =
            projector::renamed(self.model_projectors.clone(), names, self.projectors.len())
        else {
            return false;
        };
        for (i, spec) in specs.into_iter().enumerate() {
            self.projectors[i].spec = spec;
            self.refresh_projector(i);
        }
        true
    }

    /// Nudge projector `name` from where the model (or its stand-in spot) put
    /// it. Cheap to call
    /// every frame: it only moves on a change.
    pub fn adjust_projector(&mut self, name: &str, adjust: ProjectorAdjust) {
        let Some(i) = self.projectors.iter().position(|p| p.spec.name == name) else {
            return;
        };
        if self.projectors[i].adjust != adjust {
            self.projectors[i].adjust = adjust;
            self.refresh_projector(i);
        }
    }

    /// Throw `input` from projector `name`, onto the set and (with
    /// [`Self::use_projectors`]) into the probes; `None` leaves it dark. Its
    /// aspect follows the picture's. Cheap to call every frame: it only
    /// rebinds on a new generation. A name not in the scene
    /// ([`Self::projectors`]) does nothing.
    pub fn bind_projector(
        &mut self,
        device: &wgpu::Device,
        name: &str,
        input: Option<EffectInput<'_>>,
    ) {
        let Some(i) = self.projectors.iter().position(|p| p.spec.name == name) else {
            return;
        };
        let input = input.and_then(|input| Some((input.texture?, input)));
        let generation = input.as_ref().map(|(_, input)| input.generation);
        if self.projectors[i].generation == generation {
            return;
        }
        match &input {
            Some((texture, input)) => {
                let image = self.projectors[i].image.id();
                self.swap_image(
                    image,
                    source::external_gpu_image(texture, input.view, input.sampler),
                );
                self.projectors[i].aspect = texture.width() as f32 / texture.height().max(1) as f32;
                self.probe
                    .set_projector_source(device, i, Some((input.view, input.sampler)));
                log::info!(
                    "Projector {name} throws {}x{} {:?}, generation {}",
                    texture.width(),
                    texture.height(),
                    texture.format(),
                    input.generation
                );
            }
            None => {
                // Dark: its outline goes back to a fresh projector's shape,
                // not the last picture's.
                self.projectors[i].aspect = projector::DEFAULT_ASPECT;
                self.probe.set_projector_source(device, i, None);
            }
        }
        self.projectors[i].generation = generation;
        self.refresh_projector(i);
    }

    /// Have the probes take the virtual projectors' light (added where beams
    /// overlap, dark outside every lit beam) instead of the flat projection of
    /// the live input.
    pub fn use_projectors(&mut self, on: bool) {
        self.probe.use_projectors(on);
    }

    /// Tell everything that draws projector `i` where it now is.
    fn refresh_projector(&mut self, i: usize) {
        let p = &self.projectors[i];
        let (uniform, clip_from_world, outline) =
            (p.uniform(), p.clip_from_world(), projector::outline(p));
        let material = p.material.clone();
        self.probe
            .set_projector_matrix(i, clip_from_world.to_cols_array_2d());
        let world = self.apps.main.world_mut();
        if let Some(mut light) = world
            .resource_mut::<Assets<projector::ProjectorLight>>()
            .get_mut(&material)
        {
            light.params = uniform;
        }
        world.resource_mut::<projector::ProjectorFrusta>().0[i] = outline;
    }

    /// Show only `crop` (`[u0, v0, u1, v1]`, 0 to 1 from the top left) of the
    /// live input, to the probes and the generated cube: a host showing one
    /// region of a larger picture. Cheap to call every frame.
    pub fn crop_input(&mut self, crop: [f32; 4]) {
        if self.input_crop == crop {
            return;
        }
        self.input_crop = crop;
        self.probe.set_crop(crop);
        if let Some(mut m) = self
            .apps
            .main
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .get_mut(&self.cube_material)
        {
            m.uv_transform = crop_transform(crop);
        }
    }

    fn restore_fallback(&mut self) {
        self.swap_image(self.source_image.id(), self.source.gpu_image());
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
        let (compiled, _) = self.pipelines();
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
        // Counted once the probes have colours too: the preview draws its
        // marks, and compiles their pipeline, only from then on.
        let settled = self.model_in_place()
            && (!self.probe.latest_colors().is_empty() || self.probes_none())
            && self.pipelines() == (compiled, true);
        self.settled = if settled {
            self.settled.saturating_add(1)
        } else {
            0
        };
        (bevy_ms, probe_ms)
    }

    /// Whether the scene draws as it will from now on: the model, and every
    /// file and texture it loads with it, has loaded and spawned, and the last
    /// steps compiled no pipeline. Bevy loads the model in the background and
    /// compiles a pipeline the first time something draws with it, on the
    /// thread that steps the scene, so a host that rests a scene steps it
    /// until it's ready, or that compile lands on the frame it's next used.
    ///
    /// ponytail: what's off camera isn't drawn, so it isn't compiled until a
    /// view turns to it; nor is the probe preview until it's switched on. A
    /// wgpu error that stops Bevy rendering also stops the count, so a scene
    /// that has stopped drawing can read as ready.
    pub fn ready(&self) -> bool {
        self.settled >= 2
    }

    /// The model and everything it loads with it have arrived, or failed for
    /// good (a missing texture, an image format there's no loader for): either
    /// way nothing more is coming, and what did arrive has spawned.
    fn model_in_place(&self) -> bool {
        use bevy::asset::{LoadState, RecursiveDependencyLoadState as Deps};
        let Some((scene, root)) = &self.model_scene else {
            return true;
        };
        let world = self.apps.main.world();
        let server = world.resource::<AssetServer>();
        if matches!(server.load_state(scene), LoadState::Failed(_)) {
            return true;
        }
        matches!(
            server.recursive_dependency_load_state(scene),
            Deps::Loaded | Deps::Failed(_)
        ) && world.get::<WorldInstance>(*root).is_some_and(|instance| {
            world
                .resource::<WorldInstanceSpawner>()
                .instance_is_ready(**instance)
        })
    }

    fn probes_none(&self) -> bool {
        self.probe
            .layout
            .fixtures
            .iter()
            .all(|f| f.probe_count == 0)
    }

    /// How many pipelines Bevy has, and whether none is still waiting (on a
    /// shader, say) to compile.
    fn pipelines(&self) -> (usize, bool) {
        let render = self
            .apps
            .sub_apps
            .get(&bevy::app::AppLabel::intern(&RenderApp));
        render.map_or((0, true), |render| {
            let cache = render.world().resource::<PipelineCache>();
            (
                cache.pipelines().count(),
                cache.waiting_pipelines().next().is_none(),
            )
        })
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
            render_app
                .world()
                .resource::<ExternalImages>()
                .0
                .get(&self.source_image.id())
                .unwrap_or(camera)
        } else {
            camera
        };
        self.presenter
            .render(device, encoder, target, source, vertex_buffer);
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
        let mut configs = self
            .apps
            .main
            .world_mut()
            .resource_mut::<GizmoConfigStore>();
        configs.config_mut::<DefaultGizmoConfigGroup>().0.enabled = on;
    }

    /// The probe engine: its layout, latest colours and timings.
    pub fn probes(&self) -> &probe::ProbeEngine {
        &self.probe
    }
}

/// The UV transform that maps a mesh's 0–1 UVs onto `[u0, v0, u1, v1]`.
fn crop_transform([u0, v0, u1, v1]: [f32; 4]) -> Affine2 {
    Affine2::from_scale_angle_translation(Vec2::new(u1 - u0, v1 - v0), 0.0, Vec2::new(u0, v0))
}

fn bind_external_images(external: Res<ExternalImages>, mut images: ResMut<RenderAssets<GpuImage>>) {
    for (&id, gpu) in &external.0 {
        let expected = gpu.texture.id();
        if images
            .get(id)
            .is_none_or(|image| image.texture.id() != expected)
        {
            images.insert(id, gpu.clone());
        }
    }
}

/// Draw each `SURFACE_<name>` node's meshes, as the glTF spawns them, with
/// that surface's material.
fn link_surfaces(
    mut commands: Commands,
    surfaces: Res<SurfaceMaterials>,
    named: Query<(Entity, &Name), Added<Name>>,
    children: Query<&Children>,
    meshes: Query<(), With<Mesh3d>>,
) {
    for (node, name) in &named {
        let Some(material) = name
            .as_str()
            .strip_prefix("SURFACE_")
            .and_then(|surface| surfaces.0.get(surface))
        else {
            continue;
        };
        let mut linked = 0;
        for entity in std::iter::once(node).chain(children.iter_descendants(node)) {
            if meshes.contains(entity) {
                commands
                    .entity(entity)
                    .insert(MeshMaterial3d(material.clone()));
                linked += 1;
            }
        }
        log::info!("{name} linked to {linked} meshes");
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
    /// The projectors in the scene, by name; none by default. The model's
    /// `PROJECTOR_<name>` places one, and one it doesn't name starts at a
    /// stand-in spot in front of the origin, aimed at it, to be placed with
    /// [`SpatialScene::adjust_projector`]. The model's `PROJECTOR_` cameras
    /// not listed here are left out.
    pub projectors: Vec<String>,
}

impl Default for SceneOptions {
    fn default() -> Self {
        Self {
            probes: probe::ProbeOptions::default(),
            probe_preview: true,
            size: [1920, 1080],
            projectors: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// wgpu's adapter and device requests resolve at once on native.
    fn ready_now<F: std::future::Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    /// A host that rests a scene steps it until `ready`, so the pipeline
    /// compile isn't left to the first frame it's used mid-show
    /// (kovvbojAV/kovvboj#51). Ready means the steps after compile nothing.
    /// GPU test: opt in with `RUSTJAY_GPU_TESTS=1`, like the ISF pixel tests.
    #[test]
    fn a_scene_is_ready_once_its_model_draws_without_compiling() {
        if std::env::var("RUSTJAY_GPU_TESTS").as_deref() != Ok("1") {
            eprintln!("RUSTJAY_GPU_TESTS != 1, skipping the scene GPU test");
            return;
        }
        let instance = wgpu::Instance::default();
        let adapter = ready_now(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("no wgpu adapter");
        let (device, queue) =
            ready_now(adapter.request_device(&Default::default())).expect("no wgpu device");
        // Bare, then as a host shows it: the probe preview on (the default),
        // and a projector lighting the model, so its overlays compile too.
        for projectors in [vec![], vec!["Left".to_string()]] {
            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/led-cube.gltf");
            let model = model::SpatialModel::load(path).expect("the sample model");
            let options = SceneOptions {
                projectors,
                ..SceneOptions::default()
            };
            assert!(options.probe_preview);
            let context = GpuContext {
                instance: &instance,
                adapter: &adapter,
                device: &device,
                queue: &queue,
            };
            let mut scene = SpatialScene::new(context, 0, Some(model), options).expect("a scene");
            let mut slowest_before = 0.0f32;
            let steps = (1..=600).find(|_| {
                slowest_before = slowest_before.max(scene.update(&device, &queue, 0.0).0);
                scene.ready()
            });
            assert!(steps.is_some(), "ready within 600 steps");
            let (compiled, idle) = scene.pipelines();
            assert!(compiled > 0 && idle, "compiled, and nothing waiting");
            let mut slowest_after = 0.0f32;
            for _ in 0..10 {
                slowest_after = slowest_after.max(scene.update(&device, &queue, 0.0).0);
            }
            assert_eq!(
                scene.pipelines(),
                (compiled, true),
                "nothing left to compile"
            );
            // And as timed, not only as counted: no step after is a compile.
            assert!(
                slowest_after * 3.0 < slowest_before,
                "after {slowest_after} ms, before {slowest_before} ms"
            );
        }
    }
    /// A probe inside a lit beam shows the projector's picture at
    /// [`SpatialScene::projector_uv`], and one outside every beam is dark, so
    /// a host flattening the set to the picture gets what the probes show.
    /// GPU test: opt in with `RUSTJAY_GPU_TESTS=1`.
    #[test]
    fn a_probe_shows_the_picture_where_projector_uv_says() {
        if std::env::var("RUSTJAY_GPU_TESTS").as_deref() != Ok("1") {
            eprintln!("RUSTJAY_GPU_TESTS != 1, skipping the projector GPU test");
            return;
        }
        use wgpu::util::DeviceExt;
        let instance = wgpu::Instance::default();
        let adapter = ready_now(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("no wgpu adapter");
        let (device, queue) =
            ready_now(adapter.request_device(&Default::default())).expect("no wgpu device");
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/led-cube.gltf");
        let model = model::SpatialModel::load(path).expect("the sample model");
        let positions = model.layout.positions.clone();
        // Not in the model, so it starts at the stand-in spot, aimed at the cube.
        let name = "Stand-in";
        let options = SceneOptions {
            projectors: vec![name.to_string()],
            probes: probe::ProbeOptions {
                projected_only: true,
                ..Default::default()
            },
            ..SceneOptions::default()
        };
        let context = GpuContext {
            instance: &instance,
            adapter: &adapter,
            device: &device,
            queue: &queue,
        };
        let mut scene = SpatialScene::new(context, 0, Some(model), options).expect("a scene");
        // Stepped first, as a host does before binding a picture.
        let ready = (0..600).any(|_| {
            scene.update(&device, &queue, 0.0);
            scene.ready()
        });
        assert!(ready, "ready within 600 steps");

        // A picture whose red is u and green is v, at each pixel's centre:
        // 4:3, not the 16:9 an unbound projector assumes, so the aspect the
        // bind gives it is the one that lands.
        let (w, h) = (256u32, 192u32);
        let pixels: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                let u = (x as f32 + 0.5) / w as f32;
                let v = (y as f32 + 0.5) / h as f32;
                [(u * 255.0).round() as u8, (v * 255.0).round() as u8, 0, 255]
            })
            .collect();
        let texture = device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: Some("uv picture"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &pixels,
        );
        let view = texture.create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let input = EffectInput {
            view: &view,
            sampler: &sampler,
            generation: 1,
            texture: Some(&texture),
        };
        scene.bind_projector(&device, name, Some(input));
        scene.use_projectors(true);

        // A few evaluations after the bind, so the newest is of the picture.
        let deadline = Instant::now() + Duration::from_secs(20);
        let first = scene.probes().completed_frame();
        while scene.probes().completed_frame() < first + 4 {
            assert!(Instant::now() < deadline, "no probe readback in 20 s");
            scene.update(&device, &queue, 0.0);
            std::thread::sleep(Duration::from_millis(10));
        }
        let colors = scene.probes().latest_colors().clone();
        let (mut lit, mut dark) = (0, 0);
        for (i, p) in positions.iter().enumerate() {
            let c = colors[i];
            match scene.projector_uv(name, [p[0], p[1], p[2]]) {
                Some([u, v]) => {
                    lit += 1;
                    let off = (c[0] - u).abs().max((c[1] - v).abs());
                    // Under a texel (1/256), with the bytes' own rounding.
                    assert!(
                        off < 0.008,
                        "probe {i} shows {c:?}, the picture at {u}, {v}"
                    );
                }
                None => {
                    dark += 1;
                    assert!(
                        c[0].max(c[1]) < 0.01,
                        "probe {i} is outside the beam but shows {c:?}"
                    );
                }
            }
        }
        assert!(
            lit > 0 && dark > 0,
            "{lit} probes lit, {dark} dark: the beam should cover part of the cube"
        );
    }
}
