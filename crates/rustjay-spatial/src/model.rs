use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use bevy::prelude::{Mat4, Vec3};
use serde::Deserialize;

use crate::probe::GeneratedLayout;

pub struct SpatialModel {
    pub path: PathBuf,
    pub layout: GeneratedLayout,
}

#[derive(Deserialize)]
struct LedBar {
    pixels: usize,
    length: f32,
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
        for node in scene.nodes() {
            collect_bars(node, Mat4::IDENTITY, &mut bars)?;
        }
        ensure!(
            !bars.is_empty(),
            "glTF {} has no LED_* nodes",
            path.display()
        );
        let layout = GeneratedLayout::from_bars(bars)?;
        log::info!(
            "Imported {}: {} LED bars, {} probes",
            path.display(),
            layout.fixtures.len(),
            layout.probe_count()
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
        Ok(Self { path, layout })
    }
}

fn collect_bars(
    node: gltf::Node<'_>,
    parent: Mat4,
    bars: &mut Vec<(String, Vec<[f32; 4]>)>,
) -> anyhow::Result<()> {
    let transform = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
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
        bars.push((name.to_owned(), positions));
    }
    for child in node.children() {
        collect_bars(child, transform, bars)?;
    }
    Ok(())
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
}
