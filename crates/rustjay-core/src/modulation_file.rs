//! How a [`ModulationEngine`] is saved.
//!
//! Format 0 (no `format` field) is before the global HSB stage was removed
//! (#419). Its assignments under the bare `hue_shift`, `saturation` and
//! `brightness` keys always meant that stage (every engine seeded `lfo_0..2`
//! onto them), so loading one drops those keys: kept, they'd now drive any
//! effect param that shares the name. Written now, the same names are an
//! effect's own params and round-trip.

use std::collections::HashMap;

use serde::Deserialize;

use crate::modulation::{ModulationEngine, ModulationSourceEntry, ParamModulation};

/// The format [`ModulationEngine`] is written in.
pub(crate) const FORMAT: u32 = 1;

pub(crate) fn write_format<S: serde::Serializer>(_: &(), s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u32(FORMAT)
}

/// [`ModulationEngine`] as stored.
#[derive(Deserialize)]
pub(crate) struct ModulationEngineFile {
    sources: Vec<ModulationSourceEntry>,
    assignments: HashMap<String, Vec<ParamModulation>>,
    #[serde(default)]
    format: u32,
}

impl From<ModulationEngineFile> for ModulationEngine {
    fn from(file: ModulationEngineFile) -> Self {
        let mut assignments = file.assignments;
        if file.format == 0 {
            for id in ["hue_shift", "saturation", "brightness"] {
                assignments.remove(id);
            }
        }
        let mut engine = ModulationEngine::default();
        engine.sources = file.sources;
        engine.assignments = assignments;
        engine
    }
}

#[cfg(test)]
mod tests {
    use super::FORMAT;
    use crate::modulation::{LFOWaveform, ModulationEngine, ModulationSource};

    /// #419: in a file from before the HSB stage was removed (no `format`),
    /// assignments under the old HSB names meant that stage, so they're
    /// dropped. Written now, the same names are an effect's own params and
    /// round-trip.
    #[test]
    fn old_hsb_assignments_are_dropped_and_new_ones_kept() {
        let mut engine = ModulationEngine::new();
        let lfo = engine.add_source(ModulationSource::LFO {
            waveform: LFOWaveform::Sine,
            frequency: 1.0,
            phase: 0.0,
            amplitude: 0.5,
            bipolar: true,
            tempo_sync: false,
            division: 2,
            phase_offset_degrees: 0.0,
            enabled: true,
            last_beat_phase: 0.0,
        });
        for id in ["hue_shift", "saturation", "brightness", "spin"] {
            engine.assign(id, &lfo, 1.0, None);
        }
        let mut json = serde_json::to_value(&engine).unwrap();
        assert_eq!(json["format"], FORMAT);

        let kept: ModulationEngine = serde_json::from_value(json.clone()).unwrap();
        for id in ["hue_shift", "saturation", "brightness", "spin"] {
            assert!(kept.has_modulation(id), "{id} written now must round-trip");
        }

        json.as_object_mut().unwrap().remove("format");
        let old: ModulationEngine = serde_json::from_value(json).unwrap();
        for id in ["hue_shift", "saturation", "brightness"] {
            assert!(
                !old.has_modulation(id),
                "{id} from an old file must be dropped"
            );
        }
        assert!(old.has_modulation("spin"), "other params are untouched");
    }
}
