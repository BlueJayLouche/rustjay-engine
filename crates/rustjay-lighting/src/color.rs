//! Fixture profiles and colour pipeline.
//!
//! A [`FixtureProfile`] describes the channel layout of one fixture (e.g. RGB,
//! RGBW, GRB). The [`color_pipeline`] turns one BGRA8 sampled pixel into the
//! fixture's channel bytes, applying output gamma, per-segment brightness/gain,
//! master dimmer, and RGBW white extraction.

use serde::{Deserialize, Serialize};

/// Identifies a fixture profile. Scene-level library uses human-readable ids
/// such as `"rgb"`, `"rgbw"`, etc.
pub type ProfileId = String;

/// One channel in a fixture's DMX footprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelRole {
    /// Red sampled from the pixel.
    Red,
    /// Green sampled from the pixel.
    Green,
    /// Blue sampled from the pixel.
    Blue,
    /// White LED channel, derived from `min(r,g,b)` via [`WhiteMode`].
    White,
    /// Amber channel (sampled or derived; M2 treats as a warm white approx.).
    Amber,
    /// UV / blacklight channel (sampled as blue-ish for now).
    Uv,
    /// Master dimmer, driven by [`SegmentColor::master_dimmer`].
    Dimmer,
    /// Pan coarse byte (high byte of 16-bit pan when paired with [`PanFine`](Self::PanFine)).
    Pan,
    /// Pan fine byte (low byte of 16-bit pan).
    PanFine,
    /// Tilt coarse byte.
    Tilt,
    /// Tilt fine byte.
    TiltFine,
    /// Beam zoom.
    Zoom,
    /// Strobe rate (0 = open / no strobe on most fixtures).
    Strobe,
    /// Gobo wheel — raw DMX byte (slot ranges are fixture-specific).
    Gobo,
    /// Constant byte (e.g. shutter open, mode select).
    Static(u8),
}

impl ChannelRole {
    pub fn label(&self) -> String {
        match self {
            ChannelRole::Red => "R".into(),
            ChannelRole::Green => "G".into(),
            ChannelRole::Blue => "B".into(),
            ChannelRole::White => "W".into(),
            ChannelRole::Amber => "A".into(),
            ChannelRole::Uv => "UV".into(),
            ChannelRole::Dimmer => "D".into(),
            ChannelRole::Pan => "P".into(),
            ChannelRole::PanFine => "Pf".into(),
            ChannelRole::Tilt => "T".into(),
            ChannelRole::TiltFine => "Tf".into(),
            ChannelRole::Zoom => "Z".into(),
            ChannelRole::Strobe => "St".into(),
            ChannelRole::Gobo => "Go".into(),
            ChannelRole::Static(v) => format!("S({})", v),
        }
    }

    /// Full human-readable name (chip tooltips, patch sheets).
    pub fn describe(&self) -> String {
        match self {
            ChannelRole::Red => "Red".into(),
            ChannelRole::Green => "Green".into(),
            ChannelRole::Blue => "Blue".into(),
            ChannelRole::White => "White".into(),
            ChannelRole::Amber => "Amber".into(),
            ChannelRole::Uv => "UV".into(),
            ChannelRole::Dimmer => "Dimmer".into(),
            ChannelRole::Pan => "Pan".into(),
            ChannelRole::PanFine => "Pan fine (16-bit low byte)".into(),
            ChannelRole::Tilt => "Tilt".into(),
            ChannelRole::TiltFine => "Tilt fine (16-bit low byte)".into(),
            ChannelRole::Zoom => "Zoom".into(),
            ChannelRole::Strobe => "Strobe".into(),
            ChannelRole::Gobo => "Gobo wheel".into(),
            ChannelRole::Static(v) => format!("Constant {v}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixtureProfile {
    pub id: ProfileId,
    pub name: String,
    /// Channel layout in DMX order.
    pub channels: Vec<ChannelRole>,
}

impl FixtureProfile {
    pub fn footprint(&self) -> usize {
        self.channels.len()
    }
}

/// How to derive a `White` channel from an RGB pixel.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum WhiteMode {
    /// No white channel.
    Off,
    /// Additive white: `w = min(r,g,b) * amount`. Brighter, less colour-accurate.
    Min { amount: f32 },
    /// Colour-accurate RGBW: extract `w = min(r,g,b) * amount` and subtract it
    /// from R/G/B. Equivalent to WLED's "Accurate" RGBW mode.
    MinSubtract { amount: f32 },
}

impl Default for WhiteMode {
    fn default() -> Self {
        Self::MinSubtract { amount: 1.0 }
    }
}

impl WhiteMode {
    pub fn label(&self) -> &'static str {
        match self {
            WhiteMode::Off => "Off",
            WhiteMode::Min { .. } => "Min",
            WhiteMode::MinSubtract { .. } => "MinSubtract",
        }
    }
}

/// Per-segment colour adjustments applied after output gamma.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SegmentColor {
    #[serde(default = "one_f32")]
    pub brightness: f32,
    #[serde(default = "default_gain")]
    pub gain: [f32; 3],
    /// Drives [`ChannelRole::Dimmer`].
    #[serde(default = "one_f32")]
    pub master_dimmer: f32,
    #[serde(default)]
    pub white: WhiteMode,
    /// Derive Amber/UV from the sampled colour (warm-white / blue
    /// approximations). Off (default) emits 0 on those channels — real amber
    /// shifts hue and real UV fluoresces, so opt in per segment.
    #[serde(default)]
    pub derive_amber_uv: bool,
}

impl Default for SegmentColor {
    fn default() -> Self {
        Self {
            brightness: 1.0,
            gain: [1.0; 3],
            master_dimmer: 1.0,
            white: WhiteMode::default(),
            derive_amber_uv: false,
        }
    }
}

fn one_f32() -> f32 {
    1.0
}

fn default_gain() -> [f32; 3] {
    [1.0; 3]
}

pub fn builtin_profiles() -> Vec<FixtureProfile> {
    vec![
        FixtureProfile {
            id: "rgb".into(),
            name: "RGB".into(),
            channels: vec![ChannelRole::Red, ChannelRole::Green, ChannelRole::Blue],
        },
        FixtureProfile {
            id: "grb".into(),
            name: "GRB".into(),
            channels: vec![ChannelRole::Green, ChannelRole::Red, ChannelRole::Blue],
        },
        FixtureProfile {
            id: "bgr".into(),
            name: "BGR".into(),
            channels: vec![ChannelRole::Blue, ChannelRole::Green, ChannelRole::Red],
        },
        FixtureProfile {
            id: "rgbw".into(),
            name: "RGBW".into(),
            channels: vec![
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
                ChannelRole::White,
            ],
        },
        FixtureProfile {
            id: "rgb_dimmer".into(),
            name: "RGB + Dimmer".into(),
            channels: vec![
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
                ChannelRole::Dimmer,
            ],
        },
        FixtureProfile {
            id: "dim_rgb".into(),
            name: "Dimmer + RGB".into(),
            channels: vec![
                ChannelRole::Dimmer,
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
            ],
        },
        FixtureProfile {
            id: "dimmer".into(),
            name: "Dimmer".into(),
            channels: vec![ChannelRole::Dimmer],
        },
        FixtureProfile {
            id: "moving_head_16bit".into(),
            name: "Moving Head 16-bit (P/T/D/RGB/St)".into(),
            channels: vec![
                ChannelRole::Pan,
                ChannelRole::PanFine,
                ChannelRole::Tilt,
                ChannelRole::TiltFine,
                ChannelRole::Dimmer,
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
                ChannelRole::Strobe,
            ],
        },
    ]
}

/// Map one BGRA8 pixel to fixture channel bytes according to `profile`.
///
/// Pipeline:
/// 1. BGRA → RGB and normalise to 0..1.
/// 2. Apply output `gamma` (sRGB display → linear LED intensity).
/// 3. Apply `gain` (white balance) and `brightness`.
/// 4. Extract/subtract white for RGBW.
/// 5. Emit bytes in `ChannelRole` order.
pub fn color_pipeline(
    bgra: [u8; 4],
    gamma: f32,
    color: &SegmentColor,
    profile: &FixtureProfile,
) -> Vec<u8> {
    // 1. Reorder BGRA → RGB and normalise.
    let mut r = (bgra[2] as f32 / 255.0).powf(gamma);
    let mut g = (bgra[1] as f32 / 255.0).powf(gamma);
    let mut b = (bgra[0] as f32 / 255.0).powf(gamma);

    r *= color.gain[0] * color.brightness;
    g *= color.gain[1] * color.brightness;
    b *= color.gain[2] * color.brightness;

    // 3. White extraction, only for a profile with a white channel to carry it:
    // subtracting it from an RGB fixture would drop every grey to black.
    let white = if profile.channels.contains(&ChannelRole::White) {
        color.white
    } else {
        WhiteMode::Off
    };
    let w = match white {
        WhiteMode::Off => 0.0,
        WhiteMode::Min { amount } | WhiteMode::MinSubtract { amount } => r.min(g).min(b) * amount,
    };
    if let WhiteMode::MinSubtract { .. } = white {
        r = (r - w).max(0.0);
        g = (g - w).max(0.0);
        b = (b - w).max(0.0);
    }

    // 4. Map to channel roles.
    let to_byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    let dimmer = to_byte(color.master_dimmer);

    profile
        .channels
        .iter()
        .map(|role| match role {
            ChannelRole::Red => to_byte(r),
            ChannelRole::Green => to_byte(g),
            ChannelRole::Blue => to_byte(b),
            ChannelRole::White => to_byte(w),
            ChannelRole::Amber if color.derive_amber_uv => to_byte((r + g) * 0.5), // warm white approx
            ChannelRole::Uv if color.derive_amber_uv => to_byte(b * 0.8),
            ChannelRole::Amber | ChannelRole::Uv => 0,
            ChannelRole::Dimmer => dimmer,
            // Movement/beam roles are cue-look concepts (see `look` module);
            // pixel mapping leaves them at rest.
            ChannelRole::Pan
            | ChannelRole::PanFine
            | ChannelRole::Tilt
            | ChannelRole::TiltFine
            | ChannelRole::Zoom
            | ChannelRole::Strobe
            | ChannelRole::Gobo => 0,
            ChannelRole::Static(v) => *v,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_profile_reorders_bgra() {
        let profile = FixtureProfile {
            id: "rgb".into(),
            name: "RGB".into(),
            channels: vec![ChannelRole::Red, ChannelRole::Green, ChannelRole::Blue],
        };
        // BGRA: blue=0, green=0, red=255, alpha=255
        let bytes = color_pipeline([0, 0, 255, 255], 2.2, &SegmentColor::default(), &profile);
        assert_eq!(bytes.len(), 3);
        // Only the red channel should be non-zero.
        assert!(bytes[0] > 200);
        assert_eq!(bytes[1], 0);
        assert_eq!(bytes[2], 0);
    }

    #[test]
    fn profile_without_white_keeps_grey_under_default_white_mode() {
        let rgb = &builtin_profiles()[0];
        let bytes = color_pipeline([128, 128, 128, 255], 1.0, &SegmentColor::default(), rgb);
        assert_eq!(bytes, [128, 128, 128]);
    }

    #[test]
    fn bytes_round_to_nearest() {
        let rgb = &builtin_profiles()[0];
        let color = SegmentColor {
            white: WhiteMode::Off,
            brightness: 0.999,
            master_dimmer: 0.999,
            ..Default::default()
        };
        // 254.7 is 255, not 254.
        assert_eq!(color_pipeline([255; 4], 1.0, &color, rgb), [255, 255, 255]);
        let dimmer = &builtin_profiles()[6];
        assert_eq!(color_pipeline([255; 4], 1.0, &color, dimmer), [255]);
    }

    #[test]
    fn grb_profile_swaps_first_two_channels() {
        let profile = FixtureProfile {
            id: "grb".into(),
            name: "GRB".into(),
            channels: vec![ChannelRole::Green, ChannelRole::Red, ChannelRole::Blue],
        };
        let bytes = color_pipeline([0, 128, 64, 255], 2.2, &SegmentColor::default(), &profile);
        // BGRA: B=0, G=128, R=64 → linear G > R.
        assert!(bytes[0] > bytes[1]);
    }

    #[test]
    fn rgbw_minsubtract_extracts_white() {
        let profile = FixtureProfile {
            id: "rgbw".into(),
            name: "RGBW".into(),
            channels: vec![
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
                ChannelRole::White,
            ],
        };
        // Neutral gray: B=G=R=128.
        let color = SegmentColor {
            white: WhiteMode::MinSubtract { amount: 1.0 },
            ..Default::default()
        };
        let bytes = color_pipeline([128, 128, 128, 255], 2.2, &color, &profile);
        // With MinSubtract, RGB should be near zero and white carries the luminance.
        assert!(bytes[0] < 5);
        assert!(bytes[1] < 5);
        assert!(bytes[2] < 5);
        assert!(bytes[3] > 20);
    }

    #[test]
    fn rgbw_min_keeps_rgb() {
        let profile = FixtureProfile {
            id: "rgbw".into(),
            name: "RGBW".into(),
            channels: vec![
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
                ChannelRole::White,
            ],
        };
        let color = SegmentColor {
            white: WhiteMode::Min { amount: 1.0 },
            ..Default::default()
        };
        let bytes = color_pipeline([128, 128, 128, 255], 2.2, &color, &profile);
        // With Min (additive), RGB stay bright and white is added on top.
        assert!(bytes[0] > 20);
        assert!(bytes[1] > 20);
        assert!(bytes[2] > 20);
        assert!(bytes[3] > 20);
    }

    #[test]
    fn dimmer_role_scales_with_master_dimmer() {
        let profile = FixtureProfile {
            id: "rgb_dimmer".into(),
            name: "RGB + Dimmer".into(),
            channels: vec![
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
                ChannelRole::Dimmer,
            ],
        };
        let color = SegmentColor {
            master_dimmer: 0.5,
            ..Default::default()
        };
        let bytes = color_pipeline([0, 0, 255, 255], 2.2, &color, &profile);
        assert_eq!(bytes[3], 128);
    }

    #[test]
    fn dim_rgb_builtin_has_dimmer_first_layout() {
        let profile = builtin_profiles()
            .into_iter()
            .find(|p| p.id == "dim_rgb")
            .expect("dim_rgb builtin profile must exist");
        assert_eq!(
            profile.channels,
            vec![
                ChannelRole::Dimmer,
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
            ]
        );

        // Dimmer occupies channel 0, RGB follow. BGRA red input → red on ch1.
        let color = SegmentColor {
            master_dimmer: 0.5,
            ..Default::default()
        };
        let bytes = color_pipeline([0, 0, 255, 255], 2.2, &color, &profile);
        assert_eq!(bytes.len(), 4);
        assert_eq!(bytes[0], 128, "ch0 = master dimmer");
        assert!(bytes[1] > 200, "ch1 = red");
        assert_eq!(bytes[2], 0, "ch2 = green");
        assert_eq!(bytes[3], 0, "ch3 = blue");
    }

    #[test]
    fn brightness_scales_all_sampled_channels() {
        let profile = FixtureProfile {
            id: "rgb".into(),
            name: "RGB".into(),
            channels: vec![ChannelRole::Red, ChannelRole::Green, ChannelRole::Blue],
        };
        let full = color_pipeline([0, 0, 255, 255], 2.2, &SegmentColor::default(), &profile);
        let half = color_pipeline(
            [0, 0, 255, 255],
            2.2,
            &SegmentColor {
                brightness: 0.5,
                ..Default::default()
            },
            &profile,
        );
        assert!(half[0] < full[0]);
    }

    #[test]
    fn amber_uv_zero_unless_derived() {
        let profile = FixtureProfile {
            id: "rgbwau".into(),
            name: "RGBWAU".into(),
            channels: vec![
                ChannelRole::Red,
                ChannelRole::Green,
                ChannelRole::Blue,
                ChannelRole::White,
                ChannelRole::Amber,
                ChannelRole::Uv,
            ],
        };
        // BGRA white pixel; white extraction Off so RGB survive to the
        // derivation step (default MinSubtract would zero them first).
        let px = [255, 255, 255, 255];
        let base = SegmentColor {
            white: WhiteMode::Off,
            ..Default::default()
        };
        let off = color_pipeline(px, 2.2, &base, &profile);
        assert_eq!((off[4], off[5]), (0, 0), "A/UV stay dark by default");
        let on = color_pipeline(
            px,
            2.2,
            &SegmentColor {
                derive_amber_uv: true,
                ..base
            },
            &profile,
        );
        assert!(on[4] > 200 && on[5] > 150, "derived A/UV follow the colour");
    }

    #[test]
    fn gain_biases_channels() {
        let profile = FixtureProfile {
            id: "rgb".into(),
            name: "RGB".into(),
            channels: vec![ChannelRole::Red, ChannelRole::Green, ChannelRole::Blue],
        };
        // BGRA: B=0, G=128, R=128. Gain doubles green, keeps red.
        let color = SegmentColor {
            gain: [1.0, 2.0, 1.0],
            ..Default::default()
        };
        let bytes = color_pipeline([0, 128, 128, 255], 2.2, &color, &profile);
        // Green is boosted, so G > R.
        assert!(bytes[1] > bytes[0]);
    }
}
