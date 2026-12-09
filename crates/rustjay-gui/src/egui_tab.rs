//! Type-erased GUI tab for egui — mirrors `AnyGuiTab`.

/// Alias for `rustjay_core::GuiTab` — the set of built-in tabs the engine renders.
pub use rustjay_core::GuiTab as BuiltinTab;

/// Type-erased GUI tab used by the egui control panel.
/// Implementors downcast app_state via `std::any::Any`.
pub trait AnyEguiTab: Send + Sync {
    /// Returns the display name of this tab.
    fn name(&self) -> &str;
    /// If Some, this tab replaces the named built-in tab instead of appending.
    fn replaces(&self) -> Option<BuiltinTab> {
        None
    }
    /// Draws the tab contents.
    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        app_state: &mut dyn std::any::Any,
        engine: &mut rustjay_core::EngineState,
    );
}

/// An app-supplied replacement for the entire control-window layout.
///
/// The built-in host draws a fixed frame: status bar, sidebar, preview panel,
/// central tab area. An app that wants its own window chrome — a menu bar,
/// its own panel split, floating windows — supplies a shell instead. When one
/// is present, `EguiControlGui::build_ui` hands it the whole frame and draws
/// none of its own furniture.
///
/// The shell receives the host so it can still reuse what the engine provides:
/// `EguiControlGui::engine` for shared state, and
/// `EguiControlGui::draw_builtin_tab` to render any built-in tab body into a
/// `Ui` of the shell's choosing — a panel, a window, wherever it wants it.
pub trait AnyEguiShell: Send + Sync {
    /// Draw the entire control window. `app_state` downcasts to the app's own
    /// state type, exactly as in [`AnyEguiTab::draw`].
    fn draw(
        &mut self,
        ui: &mut egui::Ui,
        app_state: &mut dyn std::any::Any,
        host: &mut crate::EguiControlGui,
    );
}

/// Draw a float parameter slider that reads from and writes to engine state.
///
/// This is the preferred way to expose effect parameters in a custom egui tab.
/// Reading from `engine` (rather than a local state field) ensures the slider
/// reflects values set by OSC, MIDI, LFO, or any other external source.
pub fn param_slider(
    ui: &mut egui::Ui,
    engine: &mut rustjay_core::EngineState,
    id: &str,
    label: &str,
    min: f32,
    max: f32,
) {
    let mut val = engine.get_param_base(id).unwrap_or(0.0);
    let map_mode = crate::map_mode_active(engine);
    let resp = ui.add_enabled(
        !map_mode,
        egui::Slider::new(&mut val, min..=max).text(label),
    );
    if map_mode {
        param_map_overlay(ui, engine, resp.rect, id);
        return;
    }
    if resp.changed() {
        engine.set_param_base(id, val);
    }
    // Where the value actually sits once modulation is applied.
    if let Some(live) = engine.get_param(id) {
        crate::egui_widgets::modulation_ghost(ui, resp.rect, val, live, min, max);
    }
}

/// [`crate::apply_param_map_overlay`] for a control that only knows its param
/// id: the name, MIDI path and range come from the param's descriptor. Draw the
/// control disabled while [`crate::map_mode_active`], then call this with its
/// rect. No-op outside map mode, or for an id nothing declares.
pub fn param_map_overlay(
    ui: &mut egui::Ui,
    engine: &mut rustjay_core::EngineState,
    rect: egui::Rect,
    id: &str,
) {
    if !crate::map_mode_active(engine) {
        return;
    }
    let Some(d) = engine.param_descriptors.iter().find(|d| d.id == id) else {
        return;
    };
    let (name, path) = (
        d.name.clone(),
        format!("{}/{}", d.category.name().to_lowercase(), d.id),
    );
    let (min, max) = (d.min, d.max);
    crate::apply_param_map_overlay(ui, engine, rect, id, &name, &path, min, max);
}

/// Draw an integer parameter slider that reads from and writes to engine state.
pub fn param_slider_int(
    ui: &mut egui::Ui,
    engine: &mut rustjay_core::EngineState,
    id: &str,
    label: &str,
    min: i32,
    max: i32,
) {
    let mut val = engine.get_param_base(id).unwrap_or(0.0).round() as i32;
    let map_mode = crate::map_mode_active(engine);
    let resp = ui.add_enabled(
        !map_mode,
        egui::Slider::new(&mut val, min..=max).text(label),
    );
    if map_mode {
        param_map_overlay(ui, engine, resp.rect, id);
    } else if resp.changed() {
        engine.set_param_base(id, val as f32);
    }
}
