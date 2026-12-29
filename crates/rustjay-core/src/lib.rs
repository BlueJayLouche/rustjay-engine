//! rustjay-core — shared types, traits, and state for the rustjay-engine ecosystem.

mod audio_state;
pub mod format;
pub mod instance;
pub mod lfo;
pub mod modulation;
mod modulation_file;
pub mod params;
pub mod plugin;
pub mod routing;
pub mod state;
pub mod tap;
pub mod vertex;

pub use format::working_format;
pub use instance::{EffectInput, EffectInstance, RenderCtx, RenderTarget};
pub use lfo::{
    BEAT_DIVISION_NAMES, BEAT_DIVISIONS, Lfo, LfoBank, LfoTarget, Waveform, beat_division_to_hz,
};
pub use modulation::{
    ADSRStage, AudioReactMode, AudioSourceValues, AudioValues, LFOWaveform, ModulationEngine,
    ModulationSource, ModulationSourceEntry, ParamModulation, StepInterpolation,
};
pub use params::{ParamCategory, ParamType, ParameterDescriptor};
pub use plugin::{
    EffectPlugin, GpuContext, MeshDescriptor, MeshTopology, Pass, PassInput, RenderGraph,
    RenderHookCtx,
};
pub use routing::{AudioRoute, AudioRoutingState, FftBand, ModulationTarget, RoutingMatrix};
pub use state::*;
pub use vertex::Vertex;
