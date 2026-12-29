use rustjay_core::EngineState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

fn default_fft_size() -> usize {
    rustjay_audio::DEFAULT_FFT_SIZE
}

fn default_target_fps() -> u32 {
    60
}

fn default_present_mode() -> rustjay_core::PresentMode {
    rustjay_core::PresentMode::AutoVsync
}

fn default_show_stage_preview() -> bool {
    true
}

fn default_midi_kind() -> rustjay_core::MidiMsgKind {
    rustjay_core::MidiMsgKind::Cc
}

fn resolve_hide_main_output(saved: Option<bool>, app_default: bool) -> bool {
    saved.unwrap_or(app_default)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MidiMappingConfig {
    pub cc: u8,
    pub channel: u8,
    pub param_path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_midi_kind")]
    pub kind: rustjay_core::MidiMsgKind,
    pub min_value: f32,
    pub max_value: f32,
}

impl Default for MidiMappingConfig {
    fn default() -> Self {
        Self {
            cc: 0,
            channel: 0,
            param_path: String::new(),
            name: String::new(),
            kind: default_midi_kind(),
            min_value: 0.0,
            max_value: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OscConfig {
    pub host: String,
    pub port: u16,
    pub enabled: bool,
    pub base_address: String,
}

impl Default for OscConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 9001,
            enabled: false,
            base_address: "/rustjay".to_string(),
        }
    }
}

/// See [`AppSettings::hsb_params`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct LegacyHsb {
    hue_shift: f32,
    saturation: f32,
    brightness: f32,
}

impl Default for LegacyHsb {
    fn default() -> Self {
        Self {
            hue_shift: 0.0,
            saturation: 1.0,
            brightness: 1.0,
        }
    }
}

fn legacy_color_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AppSettings {
    pub output_width: u32,
    pub output_height: u32,
    pub internal_width: u32,
    pub internal_height: u32,
    /// The removed global HSB stage (#419). Engines up to d81d56d require
    /// both fields, and without them start on defaults and then save over
    /// the file, so they're still written, at identity. A loaded value is
    /// only reported (see `apply_to_state`).
    // ponytail: drop once no supported build predates #419.
    #[serde(default)]
    hsb_params: LegacyHsb,
    #[serde(default = "legacy_color_enabled")]
    color_enabled: bool,
    pub audio_enabled: bool,
    pub audio_amplitude: f32,
    pub audio_smoothing: f32,
    pub audio_normalize: bool,
    pub audio_pink_noise: bool,
    /// The beat tracker on the learned activation; configs from before it load as off.
    #[serde(default)]
    pub audio_model: bool,
    /// Onsets from the learned model. Configs from before it load as
    /// `audio_model` was: the beat model used to switch the onsets too.
    /// Never written as `null`, which a plain bool can't read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_onset_model: Option<bool>,
    #[serde(default = "default_fft_size")]
    pub audio_fft_size: usize,
    pub audio_device: Option<String>,
    #[cfg(feature = "ndi")]
    pub ndi_stream_name: String,
    #[cfg(feature = "ndi")]
    pub ndi_include_alpha: bool,
    #[cfg(target_os = "macos")]
    pub syphon_server_name: String,
    #[cfg(target_os = "windows")]
    pub spout_output_name: String,
    #[cfg(target_os = "linux")]
    pub v4l2_device_path: String,
    pub midi_enabled: bool,
    pub midi_device: Option<String>,
    pub midi_mappings: Vec<MidiMappingConfig>,
    pub osc: OscConfig,
    pub web_host: String,
    pub web_port: u16,
    #[serde(default)]
    pub web_lan_trust: bool,
    pub ui_scale: f32,
    pub show_preview: bool,
    /// `None` lets an application supply its default until the user saves a choice.
    #[serde(default)]
    pub hide_main_output: Option<bool>,
    #[serde(default = "default_show_stage_preview")]
    pub show_stage_preview: bool,
    #[serde(default = "default_target_fps")]
    pub target_fps: u32,
    #[serde(default = "default_present_mode")]
    pub present_mode: rustjay_core::PresentMode,
    /// Effect-declared custom parameter values.
    #[serde(default)]
    pub custom_params: HashMap<String, f32>,
    /// Webcam device index to start automatically on launch (None = do not autostart).
    #[serde(default)]
    pub startup_webcam_device: Option<usize>,
    /// Quick-slot assignments by preset name; index = slot - 1.
    #[serde(default)]
    pub preset_quick_slots: [Option<String>; 8],
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            output_width: 1920,
            output_height: 1080,
            internal_width: 1920,
            internal_height: 1080,
            hsb_params: LegacyHsb::default(),
            color_enabled: true,
            audio_enabled: true,
            audio_amplitude: 1.0,
            audio_smoothing: 0.5,
            audio_normalize: true,
            audio_pink_noise: false,
            audio_model: false,
            audio_onset_model: Some(true),
            audio_fft_size: rustjay_audio::DEFAULT_FFT_SIZE,
            audio_device: None,
            #[cfg(feature = "ndi")]
            ndi_stream_name: "RustJay".to_string(),
            #[cfg(feature = "ndi")]
            ndi_include_alpha: false,
            #[cfg(target_os = "macos")]
            syphon_server_name: "RustJay".to_string(),
            #[cfg(target_os = "windows")]
            spout_output_name: "RustJay".to_string(),
            #[cfg(target_os = "linux")]
            v4l2_device_path: "/dev/video12".to_string(),
            midi_enabled: false,
            midi_device: None,
            midi_mappings: Vec::new(),
            osc: OscConfig::default(),
            web_host: "0.0.0.0".to_string(),
            web_port: 8081,
            web_lan_trust: false,
            ui_scale: 1.0,
            show_preview: true,
            hide_main_output: None,
            show_stage_preview: true,
            target_fps: 60,
            present_mode: rustjay_core::PresentMode::AutoVsync,
            custom_params: HashMap::new(),
            startup_webcam_device: None,
            preset_quick_slots: [const { None }; 8],
        }
    }
}

impl AppSettings {
    pub fn load(app_name: &str) -> anyhow::Result<Self> {
        let path = Self::config_path(app_name)?;
        let tmp_path = path.with_extension("json.tmp");
        if tmp_path.exists() {
            log::warn!(
                "Found leftover {:?} — previous save may have been interrupted.",
                tmp_path
            );
        }
        if !path.exists() {
            log::info!("No config file found at {:?}, using defaults", path);
            return Ok(Self::default());
        }
        let metadata = std::fs::metadata(&path)?;
        // Limit file size to mitigate stack-overflow DoS from deeply nested JSON.
        if metadata.len() > 65_536 {
            return Err(anyhow::anyhow!(
                "Config file too large: {} bytes (max 64 KiB)",
                metadata.len()
            ));
        }
        let content = std::fs::read_to_string(&path)?;
        let mut settings: AppSettings = serde_json::from_str(&content)?;
        // Migrate: old configs set web_host to "127.0.0.1" (the former default),
        // which makes the web remote unreachable from phones. Upgrade to 0.0.0.0.
        if settings.web_host == "127.0.0.1" {
            log::info!("Migrating web_host from 127.0.0.1 to 0.0.0.0 for LAN access");
            settings.web_host = "0.0.0.0".to_string();
        }
        settings.validate()?;
        log::info!("Loaded settings from {:?}", path);
        Ok(settings)
    }

    fn validate(&self) -> anyhow::Result<()> {
        const MAX_DIM: u32 = 4096;
        const VALID_FFT_SIZES: &[usize] = &[1024, 2048, 4096, 8192];

        if self.internal_width > MAX_DIM
            || self.internal_height > MAX_DIM
            || self.output_width > MAX_DIM
            || self.output_height > MAX_DIM
        {
            return Err(anyhow::anyhow!(
                "Output/internal dimensions out of range (max {})",
                MAX_DIM
            ));
        }
        if !VALID_FFT_SIZES.contains(&self.audio_fft_size) {
            return Err(anyhow::anyhow!(
                "Invalid audio_fft_size: {} (valid: {:?})",
                self.audio_fft_size,
                VALID_FFT_SIZES
            ));
        }
        if self.custom_params.len() > 256 {
            return Err(anyhow::anyhow!(
                "Too many custom params: {} (max 256)",
                self.custom_params.len()
            ));
        }
        const VALID_FPS: &[u32] = &[24, 30, 48, 60, 90, 120];
        if !VALID_FPS.contains(&self.target_fps) {
            return Err(anyhow::anyhow!(
                "Invalid target_fps: {} (valid: {:?})",
                self.target_fps,
                VALID_FPS
            ));
        }
        Ok(())
    }

    pub fn save(&self, app_name: &str) -> anyhow::Result<()> {
        let path = Self::config_path(app_name)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = path.with_extension("json.tmp");
        let content = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp_path, &content)?;
        std::fs::rename(&tmp_path, &path)?;
        log::info!("Saved settings to {:?}", path);
        Ok(())
    }

    pub fn config_path(app_name: &str) -> anyhow::Result<PathBuf> {
        let dirs =
            dirs::config_dir().ok_or_else(|| anyhow::anyhow!("Could not find config directory"))?;
        Ok(dirs.join("rustjay").join(format!("{}.json", app_name)))
    }

    pub fn apply_to_state(&self, state: &mut EngineState, hide_main_output_by_default: bool) {
        state.output_width = self.output_width;
        state.output_height = self.output_height;
        state.no_primary_output =
            resolve_hide_main_output(self.hide_main_output, hide_main_output_by_default);
        state.resolution.internal_width = self.internal_width;
        state.resolution.internal_height = self.internal_height;
        if self.color_enabled && self.hsb_params != LegacyHsb::default() {
            log::warn!(
                "Settings carry a hue/saturation/brightness grade ({:?}); the global HSB \
                 stage was removed (#419), so it no longer applies. Grade with an effect.",
                self.hsb_params
            );
        }
        state.audio.enabled = self.audio_enabled;
        state.audio.amplitude = self.audio_amplitude;
        state.audio.smoothing = self.audio_smoothing;
        state.audio.normalize = self.audio_normalize;
        state.audio.pink_noise_shaping = self.audio_pink_noise;
        state.audio.model = self.audio_model;
        state.audio.onset_model = self.audio_onset_model.unwrap_or(self.audio_model);
        state.audio.fft_size = self.audio_fft_size;
        state.audio.selected_device = self.audio_device.clone();
        #[cfg(feature = "ndi")]
        {
            state.ndi_output.stream_name = self.ndi_stream_name.clone();
            state.ndi_output.include_alpha = self.ndi_include_alpha;
        }
        #[cfg(target_os = "macos")]
        {
            state.syphon_output.server_name = self.syphon_server_name.clone();
        }
        #[cfg(target_os = "windows")]
        {
            state.spout_output.sender_name = self.spout_output_name.clone();
        }
        #[cfg(target_os = "linux")]
        {
            state.v4l2_output.device_path = self.v4l2_device_path.clone();
        }
        state.osc_host = self.osc.host.clone();
        state.osc_port = self.osc.port;
        state.osc_enabled = self.osc.enabled;
        state.web_host = self.web_host.clone();
        state.web_port = self.web_port;
        state.web_lan_trust = self.web_lan_trust;
        state.ui_scale = self.ui_scale;
        state.show_preview = self.show_preview;
        state.show_stage_preview = self.show_stage_preview;
        state.target_fps = self.target_fps;
        state.present_mode = self.present_mode;
        // Store the desired startup device; the engine issues StartWebcam once
        // the InputManager is ready (avoids the command being silently dropped
        // if it fires before the InputManager is initialised).
        state.startup_webcam_device = self.startup_webcam_device;
        state.preset_quick_slot_names = self.preset_quick_slots.clone();

        // Restore MIDI device and mappings into EngineState so the GLES2 init
        // block can reconnect the manager after it is created.
        state.midi_enabled = self.midi_enabled;
        state.midi_selected_device = self.midi_device.clone();
        state.midi_mappings = self
            .midi_mappings
            .iter()
            .map(|m| rustjay_core::MidiMappingSnapshot {
                name: if m.name.is_empty() {
                    m.param_path
                        .split('/')
                        .next_back()
                        .unwrap_or(&m.param_path)
                        .to_string()
                } else {
                    m.name.clone()
                },
                param_path: m.param_path.clone(),
                kind: m.kind,
                selector: m.cc,
                channel: m.channel,
                min_value: m.min_value,
                max_value: m.max_value,
            })
            .collect();

        for (id, value) in &self.custom_params {
            if let Some(i) = state.param_descriptors.iter().position(|d| &d.id == id) {
                state.custom_param_bases[i] = *value;
                state.custom_params[i] = *value;
            } else {
                log::warn!(
                    "Config parameter '{}' not found in current descriptors, skipping",
                    id
                );
            }
        }
        // Last, so `--bind` and friends win over the saved web settings above.
        crate::apply_cli_args(state, std::env::args().skip(1));
    }

    pub fn from_state(state: &EngineState) -> Self {
        Self {
            output_width: state.output_width,
            output_height: state.output_height,
            internal_width: state.resolution.internal_width,
            internal_height: state.resolution.internal_height,
            hsb_params: LegacyHsb::default(),
            color_enabled: true,
            audio_enabled: state.audio.enabled,
            audio_amplitude: state.audio.amplitude,
            audio_smoothing: state.audio.smoothing,
            audio_normalize: state.audio.normalize,
            audio_pink_noise: state.audio.pink_noise_shaping,
            audio_model: state.audio.model,
            audio_onset_model: Some(state.audio.onset_model),
            audio_fft_size: state.audio.fft_size,
            audio_device: state.audio.selected_device.clone(),
            #[cfg(feature = "ndi")]
            ndi_stream_name: state.ndi_output.stream_name.clone(),
            #[cfg(feature = "ndi")]
            ndi_include_alpha: state.ndi_output.include_alpha,
            #[cfg(target_os = "macos")]
            syphon_server_name: state.syphon_output.server_name.clone(),
            #[cfg(target_os = "windows")]
            spout_output_name: state.spout_output.sender_name.clone(),
            #[cfg(target_os = "linux")]
            v4l2_device_path: state.v4l2_output.device_path.clone(),
            midi_enabled: state.midi_enabled,
            midi_device: state.midi_selected_device.clone(),
            midi_mappings: state
                .midi_mappings
                .iter()
                .map(|m| MidiMappingConfig {
                    cc: m.selector,
                    channel: m.channel,
                    param_path: m.param_path.clone(),
                    name: m.name.clone(),
                    kind: m.kind,
                    min_value: m.min_value,
                    max_value: m.max_value,
                })
                .collect(),
            osc: OscConfig {
                host: state.osc_host.clone(),
                port: state.osc_port,
                enabled: state.osc_enabled,
                base_address: "/rustjay".to_string(),
            },
            web_host: state.web_host.clone(),
            web_port: state.web_port,
            web_lan_trust: state.web_lan_trust,
            ui_scale: state.ui_scale,
            show_preview: state.show_preview,
            hide_main_output: Some(state.no_primary_output),
            show_stage_preview: state.show_stage_preview,
            target_fps: state.target_fps,
            present_mode: state.present_mode,
            custom_params: state
                .param_descriptors
                .iter()
                .enumerate()
                .map(|(i, d)| (d.id.clone(), state.custom_param_bases[i]))
                .collect(),
            // Persist the active device so next launch auto-restarts it.
            // Fall back to the desired startup device if the webcam never started this
            // session (e.g. app was killed before device discovery completed).
            startup_webcam_device: state.input.device_index.or(state.startup_webcam_device),
            preset_quick_slots: state.preset_quick_slot_names.clone(),
        }
    }
}

pub(crate) struct ConfigManager {
    pub settings: AppSettings,
    pub app_name: String,
}

impl ConfigManager {
    pub fn new(app_name: &str) -> Self {
        let settings = AppSettings::load(app_name).unwrap_or_default();
        Self {
            settings,
            app_name: app_name.to_string(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.settings.save(&self.app_name)
    }
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, resolve_hide_main_output};
    use rustjay_core::EngineState;

    /// #419: settings written now still open on engines up to d81d56d, which
    /// require `hsb_params` and `color_enabled` and save defaults over the
    /// file without them.
    #[test]
    fn settings_keep_the_fields_old_engines_require() {
        let json = serde_json::to_value(AppSettings::from_state(&EngineState::new())).unwrap();
        assert_eq!(
            json["hsb_params"],
            serde_json::json!({"hue_shift": 0.0, "saturation": 1.0, "brightness": 1.0})
        );
        assert_eq!(json["color_enabled"], true);
    }

    /// The model switches: a config from before them loads with both off; one
    /// from before the onset switch keeps the beat model's onsets; new
    /// settings have the Onset model on; and a saved choice comes back.
    #[test]
    fn the_model_switches_are_saved_and_old_configs_load_without_them() {
        let old = |model: Option<bool>| {
            let mut json = serde_json::to_value(AppSettings::default()).unwrap();
            let fields = json.as_object_mut().unwrap();
            fields.remove("audio_model");
            fields.remove("audio_onset_model");
            if let Some(m) = model {
                fields.insert("audio_model".into(), m.into());
            }
            let mut state = EngineState::new();
            serde_json::from_value::<AppSettings>(json)
                .unwrap()
                .apply_to_state(&mut state, false);
            (state.audio.model, state.audio.onset_model)
        };
        assert_eq!(old(None), (false, false));
        assert_eq!(old(Some(false)), (false, false));
        assert_eq!(
            old(Some(true)),
            (true, true),
            "the beat model's onsets carry over"
        );
        // New settings start with the onsets on the model.
        let mut fresh = EngineState::new();
        AppSettings::default().apply_to_state(&mut fresh, false);
        assert!(
            fresh.audio.onset_model,
            "the Onset model is on for new settings"
        );

        for (model, onset_model) in [(true, true), (true, false), (false, true)] {
            let mut state = EngineState::new();
            state.audio.model = model;
            state.audio.onset_model = onset_model;
            let saved = serde_json::to_string(&AppSettings::from_state(&state)).unwrap();
            let mut loaded = EngineState::new();
            serde_json::from_str::<AppSettings>(&saved)
                .unwrap()
                .apply_to_state(&mut loaded, false);
            assert_eq!(
                (loaded.audio.model, loaded.audio.onset_model),
                (model, onset_model),
                "saved and loaded"
            );
        }
        // Never `null`: the field's first form, a plain bool, can't read it.
        let unset = AppSettings {
            audio_onset_model: None,
            ..AppSettings::default()
        };
        let json = serde_json::to_value(&unset).unwrap();
        assert!(json.get("audio_onset_model").is_none(), "{json}");
    }

    #[test]
    fn saved_main_output_preference_overrides_plugin_default() {
        assert!(!resolve_hide_main_output(None, false));
        assert!(resolve_hide_main_output(None, true));
        assert!(!resolve_hide_main_output(Some(false), true));
        assert!(resolve_hide_main_output(Some(true), false));
    }
}
