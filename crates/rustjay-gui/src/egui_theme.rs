//! HUD / instrument-panel dark theme for egui — matches the web remote control aesthetic.
//!
//! Drop-in replacement for the previous Ableton/Resolume-inspired theme. The colour
//! constants in the `colors` sub-module keep their *names* (ACCENT_CYAN, ACCENT_AMBER, …)
//! so existing tabs compile unchanged — they just resolve to the new HUD palette.
//!
//! Aesthetic notes:
//! - Square corners (0px radius) everywhere — the HUD look uses crisp orthogonal edges.
//! - Monospace as the default text style. Proportional is still available for body copy.
//! - Hairline borders (1px, low-opacity white) instead of solid grey strokes.
//! - Amber is the primary signal colour; green = online; red = alert; cool = secondary.

// The palette constants below are self-documenting by name.
#![allow(missing_docs)]

use egui::{Color32, Context, CornerRadius, FontFamily, FontId, Stroke, Style, TextStyle, Visuals};

/// The UI face of a [`Palette::proportional`] preset: Figtree, under the SIL
/// Open Font License (`assets/fonts/Figtree-OFL.txt`).
pub const UI_FAMILY: &str = "Figtree";
/// Its semibold, for headings.
pub const UI_STRONG_FAMILY: &str = "Figtree SemiBold";

/// egui's bundled fonts, plus Hack (already bundled as the monospace face) as the
/// last Proportional fallback. Ubuntu-Light has no arrows or shapes (→ ← ▼ ● ≡), so
/// without this they draw as boxes. Apps adding their own fonts start from this.
///
/// Figtree comes as two *named* families, [`UI_FAMILY`] and [`UI_STRONG_FAMILY`],
/// each falling back through the Proportional chain for the glyphs it lacks.
/// Named rather than put in front of Proportional, so an app's existing
/// proportional text keeps its face unless it picks a preset that asks for Figtree.
pub fn font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .push("Hack".to_owned());
    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for (family, data) in [
        (
            UI_FAMILY,
            &include_bytes!("../assets/fonts/Figtree-Regular.ttf")[..],
        ),
        (
            UI_STRONG_FAMILY,
            &include_bytes!("../assets/fonts/Figtree-SemiBold.ttf")[..],
        ),
    ] {
        fonts.font_data.insert(
            family.to_owned(),
            std::sync::Arc::new(egui::FontData::from_static(data)),
        );
        let mut chain = vec![family.to_owned()];
        chain.extend(fallback.iter().cloned());
        fonts
            .families
            .insert(FontFamily::Name(family.into()), chain);
    }
    fonts
}

/// Install [`font_definitions`]. Once per context, before the first frame.
pub fn install_fonts(ctx: &Context) {
    ctx.set_fonts(font_definitions());
}

pub fn apply_professional_theme(ctx: &Context) {
    let mut style = Style::default();

    // ── Palette ──────────────────────────────────────────────────────────────
    // Read from the active palette so a preset swap repaints egui's own
    // widget visuals, not just the hand-painted HUD chrome.
    let p = palette();
    let (bg, surface, surface_2) = (p.bg, p.surface, p.surface_2);
    let (hair, hair_2, hair_3) = (p.hair, p.hair_2, p.hair_3);
    let (ink, ink_2) = (p.ink, p.ink_2);
    let (amber, amber_dim) = (p.accent, p.accent_dim);

    // ── Global visuals ───────────────────────────────────────────────────────
    style.visuals = Visuals::dark();
    // The HUD presets paint every word in ink, whatever the widget's state. A
    // preset with a `chosen_ink` leaves text to each widget instead: egui bakes
    // an override into the text before the widget sees it, so it is the only
    // way a chosen tab's text can take that ink.
    style.visuals.override_text_color = p.chosen_ink.is_none().then_some(ink);
    style.visuals.panel_fill = bg;
    style.visuals.window_fill = surface;
    style.visuals.window_stroke = Stroke::new(1.0_f32, hair_2);

    // Non-interactive (labels, group backgrounds)
    style.visuals.widgets.noninteractive.bg_fill = surface;
    style.visuals.widgets.noninteractive.weak_bg_fill = surface;
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, hair);
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, ink);

    // Inactive (buttons at rest, sliders track)
    style.visuals.widgets.inactive.bg_fill = surface_2;
    style.visuals.widgets.inactive.weak_bg_fill = surface_2;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, hair_2);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, ink_2);

    // Hovered
    style.visuals.widgets.hovered.bg_fill = p.bg_hover;
    style.visuals.widgets.hovered.weak_bg_fill = p.bg_hover;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, hair_3);
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, ink);

    // Active (pressed, dragged)
    style.visuals.widgets.active.bg_fill = p.bg_active;
    style.visuals.widgets.active.weak_bg_fill = p.bg_active;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, amber);
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, ink);

    // Open (combobox dropdown, etc.)
    style.visuals.widgets.open.bg_fill = p.bg_hover;
    style.visuals.widgets.open.weak_bg_fill = p.bg_hover;
    style.visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, amber_dim);
    style.visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, ink);

    // Selection (highlighted slider fill, selected list rows)
    style.visuals.selection.bg_fill = amber;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, p.chosen_ink.unwrap_or(amber));

    style.visuals.hyperlink_color = amber;
    style.visuals.faint_bg_color = bg;
    style.visuals.extreme_bg_color = bg;
    style.visuals.code.bg_color = surface_2;
    style.visuals.warn_fg_color = amber;
    style.visuals.error_fg_color = Color32::from_rgb(0xe8, 0x63, 0x4a);

    // Corners: square for the HUD presets, the defining structural choice of
    // that look; rounded for the ones that set a radius. Windows and menus
    // take twice a widget's, as cards round more than the buttons on them.
    let widget = CornerRadius::same(p.radius);
    let window = CornerRadius::same(p.radius.saturating_mul(2));
    style.visuals.window_corner_radius = window;
    style.visuals.menu_corner_radius = window;
    style.visuals.widgets.noninteractive.corner_radius = widget;
    style.visuals.widgets.inactive.corner_radius = widget;
    style.visuals.widgets.hovered.corner_radius = widget;
    style.visuals.widgets.active.corner_radius = widget;
    style.visuals.widgets.open.corner_radius = widget;
    style.visuals.window_shadow = egui::epaint::Shadow::NONE;
    style.visuals.popup_shadow = egui::epaint::Shadow::NONE;
    style.visuals.collapsing_header_frame = true;
    style.visuals.indent_has_left_vline = true;

    // ── Typography ───────────────────────────────────────────────────────────
    // Monospace everywhere gives the HUD its instrument feel; a proportional
    // preset sets words in Figtree instead, and keeps numbers monospace
    // (`drag_value_text_style`) so a value does not shuffle sideways as its
    // digits change.
    style.text_styles = if p.proportional {
        let ui = FontFamily::Name(UI_FAMILY.into());
        [
            (
                TextStyle::Heading,
                FontId::new(15.0, FontFamily::Name(UI_STRONG_FAMILY.into())),
            ),
            (TextStyle::Body, FontId::new(13.0, ui.clone())),
            (
                TextStyle::Monospace,
                FontId::new(12.5, FontFamily::Monospace),
            ),
            (TextStyle::Button, FontId::new(13.0, ui.clone())),
            (TextStyle::Small, FontId::new(11.0, ui)),
        ]
        .into()
    } else {
        [
            (TextStyle::Heading, FontId::new(15.0, FontFamily::Monospace)),
            (TextStyle::Body, FontId::new(12.5, FontFamily::Monospace)),
            (
                TextStyle::Monospace,
                FontId::new(12.5, FontFamily::Monospace),
            ),
            (TextStyle::Button, FontId::new(12.0, FontFamily::Monospace)),
            (TextStyle::Small, FontId::new(10.5, FontFamily::Monospace)),
        ]
        .into()
    };
    if p.proportional {
        style.drag_value_text_style = TextStyle::Monospace;
    }

    // ── Spacing ──────────────────────────────────────────────────────────────
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(12);
    style.spacing.button_padding = egui::vec2(10.0, 6.0);
    style.spacing.indent = 16.0;
    style.spacing.scroll.bar_width = 8.0;
    style.spacing.scroll.handle_min_length = 24.0;
    style.spacing.slider_width = 200.0;

    ctx.set_global_style(style);
}

/// Colour constants — names preserved from the previous theme for compatibility.
/// `ACCENT_CYAN` now resolves to the HUD amber so existing call sites
/// (`.color(ACCENT_CYAN)` for headings, highlights, etc.) automatically pick up the new look.
/// Every colour role the GUI paints with.
///
/// Roles, not colours: `signal` means "this is online", not "this is green".
/// A preset assigns colours to roles; call sites ask for the role. Swapping a
/// preset therefore repaints the whole UI without touching a single call site.
///
/// The base roles (`bg`, `surface*`, `hair*`, `ink*`) are addressable even
/// though the shipped presets currently only differ in their accents — a future
/// preset can restyle the ground without any further plumbing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub surface_2: Color32,
    pub hair: Color32,
    pub hair_2: Color32,
    pub hair_3: Color32,

    pub ink: Color32,
    pub ink_2: Color32,
    pub ink_3: Color32,
    pub ink_4: Color32,

    /// Primary accent — selection, active strokes, the wordmark.
    pub accent: Color32,
    /// Dimmed primary, for open-but-not-active chrome.
    pub accent_dim: Color32,
    /// "Online" / healthy.
    pub signal: Color32,
    /// "Something is wrong".
    pub alert: Color32,
    /// Secondary accent.
    pub cool: Color32,

    pub bg_hover: Color32,
    pub bg_active: Color32,
    /// Text on the accent, where egui fills a chosen tab or row with it.
    /// `None` keeps the HUD's every-word-in-ink, chosen text included; Noir
    /// sets near-black, which reads at about 6:1 on its magenta where its
    /// light ink manages under 3:1.
    pub chosen_ink: Option<Color32>,

    /// Eight FFT band colours, low to high.
    pub fft_bands: [Color32; 8],

    // Shape and type, not colour: a preset is a whole look.
    /// Corner radius of a widget, in points; windows, menus and cards take
    /// twice it. 0 is the HUD's square edge.
    pub radius: u8,
    /// Words in Figtree rather than monospace. Numbers stay monospace.
    pub proportional: bool,
}

impl Palette {
    /// The amber HUD the engine has always shipped. Default for every app.
    pub const HUD_AMBER: Self = Self {
        bg: Color32::from_rgb(0x07, 0x09, 0x0b),
        surface: Color32::from_rgb(0x0c, 0x10, 0x14),
        surface_2: Color32::from_rgb(0x11, 0x16, 0x1c),
        hair: Color32::from_rgba_premultiplied(15, 15, 16, 16),
        hair_2: Color32::from_rgba_premultiplied(30, 30, 32, 32),
        hair_3: Color32::from_rgba_premultiplied(56, 56, 60, 56),
        ink: Color32::from_rgb(0xe8, 0xeb, 0xee),
        ink_2: Color32::from_rgb(0xaa, 0xb1, 0xb9),
        ink_3: Color32::from_rgb(0x6a, 0x72, 0x80),
        ink_4: Color32::from_rgb(0x3a, 0x40, 0x48),
        accent: Color32::from_rgb(0xe8, 0xa0, 0x4a),
        accent_dim: Color32::from_rgb(0x8a, 0x5e, 0x2b),
        signal: Color32::from_rgb(0x46, 0xd4, 0x86),
        alert: Color32::from_rgb(0xe8, 0x63, 0x4a),
        cool: Color32::from_rgb(0x7e, 0xc6, 0xd6),
        bg_hover: Color32::from_rgb(0x18, 0x1f, 0x27),
        bg_active: Color32::from_rgb(0x22, 0x2c, 0x37),
        chosen_ink: None,
        fft_bands: [
            Color32::from_rgb(0xe8, 0x63, 0x4a),
            Color32::from_rgb(0xe8, 0x83, 0x3a),
            Color32::from_rgb(0xe8, 0xa0, 0x4a),
            Color32::from_rgb(0xd9, 0xc2, 0x5a),
            Color32::from_rgb(0x9c, 0xd4, 0x6a),
            Color32::from_rgb(0x46, 0xd4, 0x86),
            Color32::from_rgb(0x7e, 0xc6, 0xd6),
            Color32::from_rgb(0xa8, 0xa0, 0xd8),
        ],
        radius: 0,
        proportional: false,
    };

    /// KOVVBOJ. Same dark ground, saturated accents.
    pub const KOVVBOJ: Self = Self {
        accent: Color32::from_rgb(0xFA, 0x32, 0xC1), // magenta
        accent_dim: Color32::from_rgb(0xA5, 0x5E, 0x58), // muted rose
        signal: Color32::from_rgb(0x32, 0xFA, 0x8B), // green
        alert: Color32::from_rgb(0xF7, 0x40, 0x31),  // red
        cool: Color32::from_rgb(0x32, 0xF8, 0xFA),   // cyan
        fft_bands: [
            Color32::from_rgb(0xF7, 0x40, 0x31),
            Color32::from_rgb(0xF8, 0x39, 0x79),
            Color32::from_rgb(0xFA, 0x32, 0xC1),
            Color32::from_rgb(0xC5, 0x62, 0xDD),
            Color32::from_rgb(0x8F, 0x93, 0xF9),
            Color32::from_rgb(0x32, 0xF8, 0xFA),
            Color32::from_rgb(0x32, 0xFA, 0xC2),
            Color32::from_rgb(0x32, 0xFA, 0x8B),
        ],
        ..Self::HUD_AMBER
    };

    /// KOVVBOJ's accents on a quieter ground: near-black panes behind hairline
    /// borders, a violet-grey ink ramp, rounded corners and Figtree for words.
    /// The ground and ink follow sikemux's Aura Noir (DESIGN.md, MIT).
    pub const KOVVBOJ_NOIR: Self = Self {
        bg: Color32::from_rgb(0x06, 0x06, 0x07),
        surface: Color32::from_rgb(0x0b, 0x0b, 0x0d),
        surface_2: Color32::from_rgb(0x15, 0x15, 0x17),
        hair: Color32::from_rgb(0x16, 0x16, 0x18),
        hair_2: Color32::from_rgb(0x1e, 0x1e, 0x21),
        hair_3: Color32::from_rgb(0x2c, 0x2c, 0x31),
        ink: Color32::from_rgb(0xe7, 0xe5, 0xef),
        ink_2: Color32::from_rgb(0xbd, 0xba, 0xc8),
        ink_3: Color32::from_rgb(0x8b, 0x88, 0x98),
        ink_4: Color32::from_rgb(0x56, 0x54, 0x61),
        accent_dim: Color32::from_rgb(0x8f, 0x2a, 0x75),
        bg_hover: Color32::from_rgb(0x19, 0x19, 0x1c),
        bg_active: Color32::from_rgb(0x23, 0x23, 0x27),
        chosen_ink: Some(Color32::from_rgb(0x0b, 0x0b, 0x0d)),
        radius: 5,
        proportional: true,
        ..Self::KOVVBOJ
    };

    /// Every shipped preset, as (id, display name). `id` is what gets persisted.
    pub const PRESETS: [(&'static str, &'static str); 3] = [
        ("hud_amber", "HUD Amber"),
        ("kovvboj", "KOVVBOJ"),
        ("kovvboj_noir", "KOVVBOJ Noir"),
    ];

    /// Look a preset up by its persisted id. Unknown ids fall back to the
    /// default rather than failing — a workspace naming a preset this build
    /// does not have should still open.
    pub fn by_id(id: &str) -> Self {
        match id {
            "kovvboj" => Self::KOVVBOJ,
            "kovvboj_noir" => Self::KOVVBOJ_NOIR,
            _ => Self::HUD_AMBER,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Palette;
    use egui::Color32;

    /// WCAG 2.2 contrast ratio of two opaque colours.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let lum = |c: Color32| {
            let l = egui::Rgba::from(c);
            0.2126 * l.r() + 0.7152 * l.g() + 0.0722 * l.b()
        };
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Where a shipped preset misses its threshold today: (preset id, check,
    /// the ratio it reaches). A row may only rise, and goes once its check
    /// passes; a new preset or role has no row, so it must pass.
    const SHORTFALLS: &[(&str, &str, f32)] = &[
        ("hud_amber", "ink_3", 2.92),
        ("hud_amber", "ink_4", 1.35),
        ("hud_amber", "alert", 4.26),
        ("hud_amber", "chosen text on accent", 1.84),
        ("kovvboj", "ink_3", 2.92),
        ("kovvboj", "ink_4", 1.35),
        ("kovvboj", "accent", 4.24),
        ("kovvboj", "alert", 3.86),
        ("kovvboj", "chosen text on accent", 2.79),
        ("kovvboj_noir", "ink_4", 2.11),
        ("kovvboj_noir", "alert", 4.27),
    ];

    /// Every role that carries text reads at 4.5:1 on every ground it can sit
    /// on (WCAG 1.4.3), chosen text included; the FFT bands are graphics and
    /// read at 3:1 (1.4.11). Hairlines and `accent_dim` (an open widget's
    /// border, beside the popup that shows it open) are decoration.
    #[test]
    fn every_preset_reads_at_wcag_aa() {
        let mut problems = Vec::new();
        for (id, _) in Palette::PRESETS {
            let p = Palette::by_id(id);
            let grounds = [p.bg, p.surface, p.surface_2, p.bg_hover, p.bg_active];
            let worst = |cs: &[Color32], on: &[Color32]| {
                let pairs = cs
                    .iter()
                    .flat_map(|&c| on.iter().map(move |&g| contrast(c, g)));
                pairs.fold(f32::MAX, f32::min)
            };
            let checks = [
                ("ink", worst(&[p.ink], &grounds), 4.5),
                ("ink_2", worst(&[p.ink_2], &grounds), 4.5),
                ("ink_3", worst(&[p.ink_3], &grounds), 4.5),
                ("ink_4", worst(&[p.ink_4], &grounds), 4.5),
                ("accent", worst(&[p.accent], &grounds), 4.5),
                ("signal", worst(&[p.signal], &grounds), 4.5),
                ("alert", worst(&[p.alert], &grounds), 4.5),
                ("cool", worst(&[p.cool], &grounds), 4.5),
                (
                    "chosen text on accent",
                    worst(&[p.chosen_ink.unwrap_or(p.ink)], &[p.accent]),
                    4.5,
                ),
                ("fft bands", worst(&p.fft_bands, &[p.bg]), 3.0),
            ];
            for (check, ratio, needs) in checks {
                match SHORTFALLS.iter().find(|r| r.0 == id && r.1 == check) {
                    None if ratio < needs => {
                        problems.push(format!("{id} {check}: {ratio:.2}:1, needs {needs}:1"))
                    }
                    Some(_) if ratio >= needs => {
                        problems.push(format!("{id} {check}: passes now, remove its row"))
                    }
                    Some((.., floor)) if ratio < floor - 0.005 => problems.push(format!(
                        "{id} {check}: {ratio:.2}:1, worse than its row's {floor}:1"
                    )),
                    _ => {}
                }
            }
        }
        assert!(problems.is_empty(), "contrast:\n{}", problems.join("\n"));
    }

    /// A preset added to `PRESETS` without a `by_id` arm would persist an id
    /// that silently loads as HUD Amber.
    #[test]
    fn every_preset_loads_by_its_own_id() {
        for (id, name) in Palette::PRESETS {
            let loaded = Palette::by_id(id);
            assert!(
                id == "hud_amber" || loaded != Palette::HUD_AMBER,
                "{name} ({id}) has no by_id arm"
            );
        }
    }
}

/// The palette every `colors::*` accessor reads.
static ACTIVE: std::sync::RwLock<Palette> = std::sync::RwLock::new(Palette::HUD_AMBER);

/// The palette currently in force.
pub fn palette() -> Palette {
    *ACTIVE.read().unwrap_or_else(|e| e.into_inner())
}

/// Swap the palette. Takes effect on the next repaint; call
/// [`apply_professional_theme`] afterwards so egui's own `Visuals` follow.
pub fn set_palette(p: Palette) {
    *ACTIVE.write().unwrap_or_else(|e| e.into_inner()) = p;
}

/// Colour roles, resolved against the active palette.
///
/// These were `const`s until the palette became swappable. They are functions
/// now so a preset change repaints without a restart; call sites read
/// `colors::amber()` rather than `colors::AMBER`.
pub mod colors {
    use super::palette;
    use egui::Color32;

    // ── Primary palette ──────────────────────────────────────────────────────
    pub fn bg() -> Color32 {
        palette().bg
    }
    pub fn surface() -> Color32 {
        palette().surface
    }
    pub fn surface_2() -> Color32 {
        palette().surface_2
    }
    pub fn hair() -> Color32 {
        palette().hair
    }
    pub fn hair_2() -> Color32 {
        palette().hair_2
    }
    pub fn hair_3() -> Color32 {
        palette().hair_3
    }

    pub fn ink() -> Color32 {
        palette().ink
    }
    pub fn ink_2() -> Color32 {
        palette().ink_2
    }
    pub fn ink_3() -> Color32 {
        palette().ink_3
    }
    pub fn ink_4() -> Color32 {
        palette().ink_4
    }

    pub fn amber() -> Color32 {
        palette().accent
    }
    pub fn amber_dim() -> Color32 {
        palette().accent_dim
    }
    pub fn signal() -> Color32 {
        palette().signal
    }
    pub fn alert() -> Color32 {
        palette().alert
    }
    pub fn cool() -> Color32 {
        palette().cool
    }

    // ── Role aliases kept from the pre-palette theme ─────────────────────────
    pub fn accent_cyan() -> Color32 {
        palette().accent
    }
    pub fn accent_amber() -> Color32 {
        palette().accent
    }
    pub fn accent_green() -> Color32 {
        palette().signal
    }
    pub fn accent_red() -> Color32 {
        palette().alert
    }
    pub fn text_primary() -> Color32 {
        palette().ink
    }
    pub fn text_secondary() -> Color32 {
        palette().ink_3
    }
    pub fn bg_widget() -> Color32 {
        palette().surface_2
    }
    pub fn bg_hover() -> Color32 {
        palette().bg_hover
    }
    pub fn bg_active() -> Color32 {
        palette().bg_active
    }
    pub fn border() -> Color32 {
        palette().hair_2
    }

    /// FFT band colours, low to high.
    pub fn fft_bands() -> [Color32; 8] {
        palette().fft_bands
    }
}
