//! Virtual projectors: the host's chosen projectors, placed by a model's
//! `PROJECTOR_<name>` camera or else at a stand-in spot, throwing a host picture onto
//! the set (a previs of a real projector), and, when the host asks, into the
//! probes in place of the flat projection.

use bevy::{
    asset::uuid_handle,
    prelude::*,
    render::render_resource::{AsBindGroup, ShaderType},
    shader::ShaderRef,
};

use crate::model::ProjectorSpec;

const SHADER: Handle<Shader> = uuid_handle!("6a1c0e8e-3d6f-4f1a-9b2e-7c5d4a3b2f10");
/// How far ahead the frustum outline is drawn, in metres.
const OUTLINE_DISTANCE: f32 = 1.5;

/// How a host nudges an imported projector: moved in metres (Spatial
/// Coordinates), turned in degrees about its own up (`yaw`) and right
/// (`pitch`) axes, and its vertical field of view widened in degrees.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ProjectorAdjust {
    pub offset: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub fov: f32,
}

/// A virtual projector in a running scene.
pub(crate) struct Projector {
    pub spec: ProjectorSpec,
    pub adjust: ProjectorAdjust,
    /// Width over height of its picture.
    pub aspect: f32,
    /// A stand-in, swapped for the host's picture on bind.
    pub image: Handle<Image>,
    pub material: Handle<ProjectorLight>,
    /// The bound picture's generation; `None` while dark.
    pub generation: Option<u64>,
}

impl Projector {
    /// Its world pose (rotation and position; the node's scale is dropped)
    /// and vertical field of view, after the host's adjustment.
    pub fn pose(&self) -> (Mat4, f32) {
        let (_, rotation, position) = self.spec.world.to_scale_rotation_translation();
        let a = self.adjust;
        let turn = Quat::from_euler(EulerRot::YXZ, a.yaw.to_radians(), a.pitch.to_radians(), 0.0);
        let world =
            Mat4::from_rotation_translation(rotation * turn, position + Vec3::from(a.offset));
        let yfov =
            (self.spec.yfov + a.fov.to_radians()).clamp(1f32.to_radians(), 170f32.to_radians());
        (world, yfov)
    }

    /// Its clip space from world space (wgpu clip): what its picture covers.
    pub fn clip_from_world(&self) -> Mat4 {
        let (world, yfov) = self.pose();
        bevy::math::proj::perspective(yfov, self.aspect, 0.05, 1000.0) * world.inverse()
    }

    /// The point of its picture that lands on `point`, as the probes sample it
    /// (`probe.wgsl`, `projected_input`): `None` behind it or outside its beam.
    pub fn picture_uv(&self, point: Vec3) -> Option<Vec2> {
        let clip = self.clip_from_world() * point.extend(1.0);
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.truncate().truncate() / clip.w;
        (ndc.x.abs() <= 1.0 && ndc.y.abs() <= 1.0)
            .then(|| Vec2::new(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5))
    }

    /// Its lens and the corners of its picture `distance` ahead, for the
    /// frustum outline.
    pub fn frustum(&self, distance: f32) -> [Vec3; 5] {
        let (world, yfov) = self.pose();
        let half_y = (yfov * 0.5).tan() * distance;
        let half_x = half_y * self.aspect;
        let at =
            |x: f32, y: f32| world.transform_point3(Vec3::new(x * half_x, y * half_y, -distance));
        [
            world.transform_point3(Vec3::ZERO),
            at(-1.0, 1.0),
            at(1.0, 1.0),
            at(1.0, -1.0),
            at(-1.0, -1.0),
        ]
    }

    pub fn uniform(&self) -> ProjectorUniform {
        ProjectorUniform {
            clip_from_world: self.clip_from_world(),
            position: self.pose().0.w_axis,
            intensity: if self.generation.is_some() { 1.0 } else { 0.0 },
        }
    }
}

#[derive(Clone, Copy, Default, ShaderType)]
pub(crate) struct ProjectorUniform {
    clip_from_world: Mat4,
    position: Vec4,
    intensity: f32,
}

/// A projector's light on one mesh, drawn over it additively.
#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub(crate) struct ProjectorLight {
    #[uniform(0)]
    pub params: ProjectorUniform,
    #[texture(1)]
    #[sampler(2)]
    pub image: Handle<Image>,
}

impl Material for ProjectorLight {
    fn fragment_shader() -> ShaderRef {
        SHADER.into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Add
    }

    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }
}

/// A copy of a set mesh that carries one projector's light.
#[derive(Component)]
struct ProjectorOverlay;

/// Every projector's light, one copy of each set mesh apiece.
#[derive(Resource, Default)]
pub(crate) struct ProjectorLights(pub Vec<Handle<ProjectorLight>>);

/// Each projector's outline: its lens, then its picture's corners.
#[derive(Resource, Default)]
pub(crate) struct ProjectorFrusta(pub Vec<[Vec3; 5]>);

#[derive(Default, Reflect, GizmoConfigGroup)]
struct ProjectorGizmos;

/// The material, shader and systems; before `App::finish`.
pub(crate) fn setup(app: &mut App) {
    // Bevy preprocesses only shaders that import; this one doesn't, so it
    // gets the material bind group's index here.
    let source = include_str!("projector.wgsl").replace(
        "#{MATERIAL_BIND_GROUP}",
        &bevy::pbr::MATERIAL_BIND_GROUP_INDEX.to_string(),
    );
    let _ = app.world_mut().resource_mut::<Assets<Shader>>().insert(
        SHADER.id(),
        Shader::from_wgsl(source, "rustjay_spatial/projector.wgsl"),
    );
    app.add_plugins(MaterialPlugin::<ProjectorLight>::default())
        .init_gizmo_group::<ProjectorGizmos>()
        .init_resource::<ProjectorLights>()
        .init_resource::<ProjectorFrusta>()
        .add_systems(Update, (light_meshes, draw_frusta));
}

/// A mesh the set just gained, not one of the projector copies.
type NewSetMesh = (Added<Mesh3d>, Without<ProjectorOverlay>);

/// Give each new set mesh a copy per projector to carry its light. A
/// `SURFACE_` mesh shows its picture directly, so takes no projector light.
fn light_meshes(
    mut commands: Commands,
    lights: Res<ProjectorLights>,
    added: Query<(Entity, &Mesh3d), NewSetMesh>,
    parents: Query<&ChildOf>,
    names: Query<&Name>,
) {
    if lights.0.is_empty() {
        return;
    }
    for (entity, mesh) in &added {
        let on_surface = std::iter::once(entity)
            .chain(parents.iter_ancestors(entity))
            .any(|e| {
                names
                    .get(e)
                    .is_ok_and(|name| name.as_str().starts_with("SURFACE_"))
            });
        if on_surface {
            continue;
        }
        commands.entity(entity).with_children(|children| {
            for light in &lights.0 {
                children.spawn((
                    Mesh3d(mesh.0.clone()),
                    MeshMaterial3d(light.clone()),
                    ProjectorOverlay,
                ));
            }
        });
    }
}

fn draw_frusta(frusta: Res<ProjectorFrusta>, mut gizmos: Gizmos<ProjectorGizmos>) {
    let color = Color::srgb(1.0, 0.8, 0.3);
    for [lens, corners @ ..] in &frusta.0 {
        for (i, corner) in corners.iter().enumerate() {
            gizmos.line(*lens, *corner, color);
            gizmos.line(*corner, corners[(i + 1) % 4], color);
        }
    }
}

pub(crate) fn outline(projector: &Projector) -> [Vec3; 5] {
    projector.frustum(OUTLINE_DISTANCE)
}

/// The scene's projectors: the host's (`wanted`, by name, first mention
/// first), each where the model's `PROJECTOR_<name>` puts it or else at a
/// stand-in spot. The model's others are left out: a projector is in the scene
/// because the host chose it.
pub(crate) fn chosen(model: Vec<ProjectorSpec>, wanted: &[String]) -> Vec<ProjectorSpec> {
    let mut names: Vec<&str> = Vec::new();
    for name in wanted {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    let missing = names
        .iter()
        .filter(|n| !model.iter().any(|s| s.name == **n))
        .count();
    let mut stand_ins = 0;
    names
        .iter()
        .map(|name| match model.iter().find(|s| s.name == *name) {
            Some(spec) => spec.clone(),
            None => {
                // Matching is exact: say so, or a typo just moves it.
                log::info!(
                    "Projector {name}: no PROJECTOR_{name} in the model, at a stand-in spot"
                );
                stand_ins += 1;
                stand_in(name, stand_ins - 1, missing)
            }
        })
        .collect()
}

/// The scene's `count` projectors renamed to `wanted`, placed as [`chosen`]
/// places them; `None` when the names make a different number of projectors
/// (one added or removed, or two now share a name).
pub(crate) fn renamed(
    model: Vec<ProjectorSpec>,
    wanted: &[String],
    count: usize,
) -> Option<Vec<ProjectorSpec>> {
    let specs = chosen(model, wanted);
    (specs.len() == count).then_some(specs)
}

/// A dark projector's width over height, as a fresh one starts.
pub(crate) const DEFAULT_ASPECT: f32 = 16.0 / 9.0;

/// Where a projector the model doesn't place starts: 6 m in front of the
/// origin at 1.5 m, aimed at it, through a 40° lens; the `index`th of `count`
/// side by side, 2 m apart.
/// ponytail: assumes a set around the origin at metre scale, as the default
/// camera does; fit to the model's bounds if sets stray far from it.
fn stand_in(name: &str, index: usize, count: usize) -> ProjectorSpec {
    let eye = Vec3::new((index as f32 - (count as f32 - 1.0) / 2.0) * 2.0, 1.5, 6.0);
    let aim = Transform::from_translation(eye).looking_at(Vec3::ZERO, Vec3::Y);
    ProjectorSpec {
        name: name.to_owned(),
        world: Mat4::from_rotation_translation(aim.rotation, eye),
        yfov: 40f32.to_radians(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projector(adjust: ProjectorAdjust) -> Projector {
        Projector {
            spec: ProjectorSpec {
                name: "P".into(),
                world: Mat4::from_translation(Vec3::new(0.0, 0.0, 10.0)),
                yfov: 0.5,
            },
            adjust,
            aspect: 16.0 / 9.0,
            image: Handle::default(),
            material: Handle::default(),
            generation: None,
        }
    }

    fn ndc(p: &Projector, world: Vec3) -> Vec2 {
        let clip = p.clip_from_world() * world.extend(1.0);
        clip.truncate().truncate() / clip.w
    }

    /// A glTF projector looks down its -Z: straight ahead lands mid-picture,
    /// right of it lands right, and an adjustment moves and turns the beam.
    #[test]
    fn a_projector_throws_down_its_minus_z_and_adjusts_about_itself() {
        let p = projector(ProjectorAdjust::default());
        assert!(ndc(&p, Vec3::ZERO).length() < 1e-5);
        assert!(ndc(&p, Vec3::new(1.0, 0.0, 0.0)).x > 0.0);
        assert!(ndc(&p, Vec3::new(0.0, 1.0, 0.0)).y > 0.0);

        let moved = projector(ProjectorAdjust {
            offset: [1.0, 0.0, 0.0],
            ..Default::default()
        });
        assert!(ndc(&moved, Vec3::new(1.0, 0.0, 0.0)).length() < 1e-5);

        // Yawed 90° left, it looks down world -X.
        let turned = projector(ProjectorAdjust {
            yaw: 90.0,
            ..Default::default()
        });
        assert!(ndc(&turned, Vec3::new(-5.0, 0.0, 10.0)).length() < 1e-4);
    }

    /// Its picture lands as the probes sample it: the middle straight ahead,
    /// u growing right and v down, nothing behind it or outside the beam.
    #[test]
    fn a_picture_lands_as_the_probes_sample_it() {
        let p = projector(ProjectorAdjust::default());
        let at = |x, y, z| p.picture_uv(Vec3::new(x, y, z));
        assert!((at(0.0, 0.0, 0.0).unwrap() - Vec2::splat(0.5)).length() < 1e-5);
        let up_right = at(0.5, 0.5, 0.0).unwrap();
        assert!(up_right.x > 0.5 && up_right.y < 0.5, "{up_right}");
        // Half the vertical field of view up is the picture's top edge.
        let top = at(0.0, 10.0 * 0.25f32.tan() * 0.999, 0.0).unwrap();
        assert!(top.y.abs() < 1e-3, "{top}");
        assert_eq!(
            at(0.0, 10.0 * 0.25f32.tan() * 1.01, 0.0),
            None,
            "above the beam"
        );
        assert_eq!(at(0.0, 0.0, 20.0), None, "behind it");
    }

    /// A rename keeps the count and places each projector by its new name, as
    /// a new scene would; a change to the set itself is not a rename.
    #[test]
    fn a_rename_keeps_the_count_and_places_by_the_new_name() {
        let left = ProjectorSpec {
            name: "Left".into(),
            world: Mat4::from_translation(Vec3::X),
            yfov: 0.5,
        };
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let renamed_to_left = renamed(vec![left.clone()], &names(&["Left", "Proj"]), 2).unwrap();
        assert_eq!(renamed_to_left[0].name, "Left");
        assert_eq!(
            renamed_to_left[0].world, left.world,
            "at the model's PROJECTOR_Left"
        );
        assert_eq!(renamed_to_left[1].name, "Proj");
        let as_new = chosen(vec![left.clone()], &names(&["Left", "Proj"]));
        assert_eq!(
            renamed_to_left[1].world, as_new[1].world,
            "where a new scene puts it"
        );
        assert!(
            renamed(vec![left.clone()], &names(&["A", "B", "C"]), 2).is_none(),
            "added"
        );
        assert!(
            renamed(vec![left.clone()], &names(&["A"]), 2).is_none(),
            "removed"
        );
        assert!(
            renamed(vec![left], &names(&["A", "A"]), 2).is_none(),
            "two now share a name"
        );
    }

    /// Only the host's projectors are in the scene: one the model places stays
    /// where it put it, one it lacks stands in aimed at the origin, one it
    /// places but the host didn't choose is left out, and a name counts once.
    #[test]
    fn only_the_chosen_projectors_are_in_the_scene() {
        let spec = |name: &str| ProjectorSpec {
            name: name.into(),
            world: Mat4::IDENTITY,
            yfov: 0.5,
        };
        let model = vec![spec("Left"), spec("Unchosen")];
        let wanted = ["Left", "Right", "Right", "Rear"].map(String::from);
        let specs = chosen(model, &wanted);
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Left", "Right", "Rear"]);
        let order = chosen(vec![spec("Left")], &["Right", "Left"].map(String::from));
        let order: Vec<&str> = order.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            order,
            ["Right", "Left"],
            "in the host's order, not the model's"
        );
        assert_eq!(specs[0].world, Mat4::IDENTITY);
        assert_ne!(specs[1].world, specs[2].world, "side by side, not stacked");
        for spec in &specs[1..] {
            let mut p = projector(ProjectorAdjust::default());
            p.spec = spec.clone();
            assert!(
                ndc(&p, Vec3::ZERO).length() < 1e-5,
                "{} aims at the origin",
                spec.name
            );
        }
    }
}
