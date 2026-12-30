use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use bevy::prelude::{Mat4, Vec3};
use serde::Deserialize;

use crate::probe::{FixturePatch, GeneratedLayout};

pub struct SpatialModel {
    pub path: PathBuf,
    pub layout: GeneratedLayout,
    /// The model's surfaces, from nodes named `SURFACE_<name>`, in file order:
    /// meshes a host shows a picture on, by name (see `SpatialScene::bind_surface`).
    pub surfaces: Vec<String>,
    /// The model's virtual projectors, from camera nodes named
    /// `PROJECTOR_<name>`, in file order.
    pub projectors: Vec<ProjectorSpec>,
}

/// A virtual projector as the glTF places it: where it is, which way it
/// looks (its node's -Z, up +Y, as a glTF camera), and its lens.
#[derive(Debug, Clone)]
pub struct ProjectorSpec {
    pub name: String,
    /// The node's world transform.
    pub world: Mat4,
    /// Vertical field of view, in radians.
    pub yfov: f32,
}

#[derive(Deserialize)]
struct LedBar {
    pixels: usize,
    length: f32,
    #[serde(default, deserialize_with = "port_text")]
    port: Option<String>,
}

/// A bar's `port`, as text: Blender's default custom property is a float, so
/// a number is a port too, `1` and `1.0` the same one.
fn port_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    use serde_json::Value;
    match Option::<Value>::deserialize(d)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(port)) => Ok(Some(port)),
        // `+ 0.0` makes -0 port 0.
        Some(Value::Number(n)) => Ok(n.as_f64().map(|n| (n + 0.0).to_string())),
        Some(other) => Err(serde::de::Error::custom(format!(
            "port must be text or a number, not {other}"
        ))),
    }
}

/// The bars that come back to a port after another port's bars (no port
/// counting as one): their universes don't follow on from the port's first
/// ones, which a controller port won't read.
fn back_on_a_port(fixtures: &[FixturePatch]) -> Vec<&FixturePatch> {
    let mut finished = std::collections::HashSet::new();
    let mut back = Vec::new();
    for pair in fixtures.windows(2) {
        if pair[0].port != pair[1].port {
            finished.insert(&pair[0].port);
            if finished.contains(&pair[1].port) {
                back.push(&pair[1]);
            }
        }
    }
    back
}

impl SpatialModel {
    pub fn load(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path
            .as_ref()
            .canonicalize()
            .with_context(|| format!("Cannot open Spatial Scene {}", path.as_ref().display()))?;
        let document = gltf::Gltf::open(&path)
            .with_context(|| format!("Cannot parse glTF {}", path.display()))?;
        let scene = document
            .scenes()
            .next()
            .with_context(|| format!("glTF {} has no scene", path.display()))?;
        let mut bars = Vec::new();
        let mut surfaces = Vec::new();
        let mut projectors = Vec::new();
        for node in scene.nodes() {
            collect(
                node,
                Mat4::IDENTITY,
                &mut bars,
                &mut surfaces,
                &mut projectors,
            )?;
        }
        // ponytail: a rig needs LEDs; a surfaces-only model needs the probe
        // engine to accept zero probes (its buffers are sized by them).
        ensure!(
            !bars.is_empty(),
            "glTF {} has no LED_* nodes",
            path.display()
        );
        let (bars, ports): (Vec<_>, Vec<_>) = bars
            .into_iter()
            .map(|(name, positions, port)| ((name, positions), port))
            .unzip();
        let mut layout = GeneratedLayout::from_bars(bars)?;
        for (fixture, port) in layout.fixtures.iter_mut().zip(ports) {
            fixture.port = port;
        }
        layout.patch_from(0, 1);
        for bar in back_on_a_port(&layout.fixtures) {
            log::warn!(
                "{} is on port {:?} again after another port's bars: keep each port's bars together",
                bar.name,
                bar.port.as_deref().unwrap_or("(none)")
            );
        }
        log::info!(
            "Imported {}: {} LED bars, {} probes, surfaces {:?}, projectors {:?}",
            path.display(),
            layout.fixtures.len(),
            layout.probe_count(),
            surfaces,
            projectors
                .iter()
                .map(|p: &ProjectorSpec| &p.name)
                .collect::<Vec<_>>()
        );
        for fixture in &layout.fixtures {
            log::info!(
                "{}: {} RGB pixels, Art-Net universe {}, channel {}",
                fixture.name,
                fixture.probe_count,
                fixture.start_universe,
                fixture.start_channel
            );
        }
        Ok(Self {
            path,
            layout,
            surfaces,
            projectors,
        })
    }
}

/// An `LED_*` node as `collect` finds it: name, probe positions, port.
type CollectedBar = (String, Vec<[f32; 4]>, Option<String>);

fn collect(
    node: gltf::Node<'_>,
    parent: Mat4,
    bars: &mut Vec<CollectedBar>,
    surfaces: &mut Vec<String>,
    projectors: &mut Vec<ProjectorSpec>,
) -> anyhow::Result<()> {
    let transform = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
    if let Some(projector) = node.name().and_then(|name| name.strip_prefix("PROJECTOR_")) {
        ensure!(
            !projector.is_empty(),
            "PROJECTOR_ needs a name after it, like PROJECTOR_Left"
        );
        let Some(yfov) = node.camera().and_then(|camera| match camera.projection() {
            gltf::camera::Projection::Perspective(lens) => Some(lens.yfov()),
            gltf::camera::Projection::Orthographic(_) => None,
        }) else {
            bail!("PROJECTOR_{projector} needs a perspective camera: it is the projector's lens");
        };
        ensure!(
            !projectors.iter().any(|p| p.name == projector),
            "two nodes are called PROJECTOR_{projector}"
        );
        projectors.push(ProjectorSpec {
            name: projector.to_owned(),
            world: transform,
            yfov,
        });
    }
    if let Some(surface) = node.name().and_then(|name| name.strip_prefix("SURFACE_")) {
        ensure!(
            !surface.is_empty(),
            "SURFACE_ needs a name after it, like SURFACE_Main"
        );
        let (meshes, unmapped) = count_uvs(&node);
        ensure!(
            meshes > 0,
            "SURFACE_{surface} has no mesh to show a picture on"
        );
        ensure!(
            unmapped == 0,
            "SURFACE_{surface} has meshes without UVs; UV-unwrap them so the picture has a place to go"
        );
        // Several nodes may share a name: one surface across several meshes.
        if !surfaces.iter().any(|s| s == surface) {
            surfaces.push(surface.to_owned());
        }
    }
    if let Some(name) = node.name().filter(|name| name.starts_with("LED_")) {
        let extras = node
            .extras()
            .as_ref()
            .with_context(|| format!("{name} needs pixels and length custom properties"))?;
        let bar: LedBar = serde_json::from_str(extras.get())
            .with_context(|| format!("Invalid custom properties on {name}"))?;
        validate_bar(name, &bar)?;
        let direction = transform.transform_vector3(Vec3::Y).normalize();
        ensure!(direction.is_finite(), "{name} has an invalid direction");
        let center = transform.transform_point3(Vec3::ZERO);
        let mut positions = Vec::with_capacity(bar.pixels);
        for pixel in 0..bar.pixels {
            let fraction = if bar.pixels == 1 {
                0.0
            } else {
                pixel as f32 / (bar.pixels - 1) as f32 - 0.5
            };
            let position = center + direction * (fraction * bar.length);
            positions.push([position.x, position.y, position.z, 1.0]);
        }
        bars.push((name.to_owned(), positions, bar.port));
    }
    for child in node.children() {
        collect(child, transform, bars, surfaces, projectors)?;
    }
    Ok(())
}

/// How many mesh primitives are at or under `node`, and how many of them have
/// no UVs.
fn count_uvs(node: &gltf::Node<'_>) -> (usize, usize) {
    let mut counts = (0, 0);
    for primitive in node.mesh().iter().flat_map(|mesh| mesh.primitives()) {
        counts.0 += 1;
        counts.1 += usize::from(primitive.get(&gltf::Semantic::TexCoords(0)).is_none());
    }
    for child in node.children() {
        let (meshes, unmapped) = count_uvs(&child);
        counts = (counts.0 + meshes, counts.1 + unmapped);
    }
    counts
}

fn validate_bar(name: &str, bar: &LedBar) -> anyhow::Result<()> {
    if !(1..=170).contains(&bar.pixels) {
        bail!("{name} pixels must be between 1 and 170");
    }
    if !bar.length.is_finite() || bar.length <= 0.0 {
        bail!("{name} length must be a positive number of metres");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::build_dmx_frame;

    #[test]
    fn sample_cube_imports_ordered_bars_and_patches_dmx() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/led-cube.gltf");
        let model = SpatialModel::load(path).unwrap();
        assert_eq!(model.layout.fixtures.len(), 12);
        assert_eq!(model.layout.probe_count(), 360);
        assert_eq!(model.layout.fixtures[0].name, "LED_00");
        assert_eq!(model.surfaces, ["Main"]);
        let [projector] = model.projectors.as_slice() else {
            panic!("one projector, got {}", model.projectors.len());
        };
        assert_eq!(projector.name, "Projector");
        assert_eq!(projector.world.w_axis.truncate(), Vec3::new(0.0, 0.5, 9.0));
        assert!((projector.yfov - 0.5).abs() < 1e-6);
        for (actual, expected) in model.layout.positions[0]
            .into_iter()
            .zip([-2.0, -2.0, -2.0, 1.0])
        {
            assert!((actual - expected).abs() < 0.00001);
        }
        for (actual, expected) in model.layout.positions[29]
            .into_iter()
            .zip([2.0, -2.0, -2.0, 1.0])
        {
            assert!((actual - expected).abs() < 0.00001);
        }
        assert_eq!(model.layout.fixtures[0].start_universe, 0);
        assert_eq!(model.layout.fixtures[5].start_universe, 1);
        assert_eq!(model.layout.fixtures[10].start_universe, 2);

        let colors = vec![[1.0, 0.0, 0.0, 1.0]; model.layout.probe_count()];
        let frame = build_dmx_frame(&model.layout, &colors);
        assert_eq!(&frame.get(0).unwrap()[..3], &[255, 0, 0]);
        assert_eq!(&frame.get(1).unwrap()[..3], &[255, 0, 0]);
        assert_eq!(&frame.get(2).unwrap()[..3], &[255, 0, 0]);
    }

    /// Port A's two 256-channel bars fill universe 0 exactly, so port B starts
    /// universe 1 without skipping one; port 3 starts a fresh universe too,
    /// written once as `3` and once as Blender's float `3.0`.
    #[test]
    fn each_port_starts_a_fresh_universe() {
        let bar = |name: &str, pixels: usize, port: &str| {
            format!(
                r#"{{"name":"LED_{name}","extras":{{"pixels":{pixels},"length":1,"port":{port}}}}}"#
            )
        };
        let load = |nodes: &[String]| {
            let scene: Vec<_> = (0..nodes.len()).map(|i| i.to_string()).collect();
            let gltf = format!(
                r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[{}]}}],"nodes":[{}]}}"#,
                scene.join(","),
                nodes.join(",")
            );
            let path =
                std::env::temp_dir().join(format!("spatial-ports-{}.gltf", std::process::id()));
            std::fs::write(&path, gltf).unwrap();
            let model = SpatialModel::load(&path);
            std::fs::remove_file(&path).unwrap();
            model
        };
        let nodes = [
            bar("a1", 85, r#""A""#),
            bar("a2", 85, r#""A""#),
            bar("b1", 1, r#""B""#),
            bar("b2", 1, r#""B""#),
            bar("c1", 24, "3"),
            bar("c2", 24, "3.0"),
        ];
        let mut layout = load(&nodes).unwrap().layout;
        let patch = |layout: &GeneratedLayout| {
            layout
                .fixtures
                .iter()
                .map(|f| (f.start_universe, f.start_channel))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            patch(&layout),
            [(0, 1), (0, 257), (1, 1), (1, 5), (2, 1), (2, 74)]
        );
        assert_eq!(layout.fixtures[5].port.as_deref(), Some("3"));
        layout.patch_from(3, 500);
        assert_eq!(
            patch(&layout),
            [(4, 1), (4, 257), (5, 1), (5, 5), (6, 1), (6, 74)]
        );
        assert!(back_on_a_port(&layout.fixtures).is_empty());
        // -0 is port 0.
        let zero = load(&[bar("z1", 1, "0"), bar("z2", 1, "-0.0")]).unwrap();
        assert_eq!(patch(&zero.layout), [(0, 1), (0, 5)]);
        // Ports that come back are the ones a host is warned about.
        let split = load(&[
            bar("1", 1, r#""A""#),
            bar("2", 1, r#""B""#),
            bar("3", 1, r#""A""#),
            bar("4", 1, r#""B""#),
        ])
        .unwrap();
        let back: Vec<_> = back_on_a_port(&split.layout.fixtures)
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(back, ["LED_3", "LED_4"]);
        let error = load(&[bar("x", 1, "true")]).err().unwrap();
        assert!(
            format!("{error:#}").contains("port must be text or a number"),
            "{error:#}"
        );
    }
}
