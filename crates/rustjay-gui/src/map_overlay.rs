//! The top bar's map modes over any param control: MIDI learn, LFO assign
//! (the popup that creates and binds modulation sources) and OSC copy.
use rustjay_core::EngineState;

/// True when a top-bar map mode (MIDI learn / LFO assign / OSC copy) is active.
///
/// Custom egui tabs that render their own param sliders should check this and,
/// when true, render the slider disabled and call [`apply_param_map_overlay`]
/// so their params participate in the map modes like the built-in tabs do.
pub fn map_mode_active(engine: &EngineState) -> bool {
    engine.midi_learn_mode || engine.lfo_assign_mode || engine.osc_copy_mode
}

/// Draw the active map-mode outline over `rect` and handle clicks on a param.
///
/// In MIDI-learn mode a click arms `StartLearn` for the param; in LFO-assign
/// mode a click opens a popup listing modulation sources to bind. `midi_path`
/// is the learn target path (conventionally `"<category>/<id>"`), `id` is the
/// engine param id (also the modulation-assignment key). In OSC-copy mode a
/// click copies the param's OSC address. No-op when no mode is active.
#[allow(deprecated)] // egui::Popup builder migration is project-wide; tracked separately
#[allow(clippy::too_many_arguments)] // overlay needs full param context; bundling adds no clarity
pub fn apply_param_map_overlay(
    ui: &mut egui::Ui,
    engine: &mut EngineState,
    rect: egui::Rect,
    id: &str,
    name: &str,
    midi_path: &str,
    min: f32,
    max: f32,
) {
    use crate::egui_theme::colors::*;

    if engine.osc_copy_mode {
        // The "<category>/<id>" path MIDI learn uses is also the param's OSC
        // address under the server's base (see `param_osc_addresses`).
        let address = format!("/rustjay/{midi_path}");
        let copied = engine.osc_copied_param.as_deref() == Some(id);
        let color = if copied {
            accent_green() // just copied
        } else {
            egui::Color32::from_rgb(90, 160, 255) // copyable: blue
        };
        ui.painter().rect_stroke(
            rect.expand(2.0),
            0.0,
            egui::Stroke::new(2.0_f32, color),
            egui::StrokeKind::Outside,
        );
        let click_id = ui.make_persistent_id(("osc_copy_click", id));
        let resp = ui
            .interact(rect, click_id, egui::Sense::click())
            .on_hover_text(if copied {
                format!("Copied {address}")
            } else {
                format!("{address}\nClick to copy")
            });
        if resp.clicked() {
            ui.ctx().copy_text(address);
            engine.osc_copied_param = Some(id.to_string());
        }
        return;
    }

    if engine.midi_learn_mode {
        let armed =
            engine.midi_learn_active && engine.midi_learning_param_name.as_deref() == Some(name);
        let color = if armed {
            egui::Color32::from_rgb(255, 120, 50) // armed: orange
        } else {
            egui::Color32::from_rgb(180, 80, 220) // mappable: purple
        };
        ui.painter().rect_stroke(
            rect.expand(2.0),
            0.0,
            egui::Stroke::new(2.0_f32, color),
            egui::StrokeKind::Outside,
        );
        let click_id = ui.make_persistent_id(("midi_map_click", id));
        if ui.interact(rect, click_id, egui::Sense::click()).clicked() {
            engine.midi_command = rustjay_core::MidiCommand::StartLearn {
                param_path: midi_path.to_string(),
                param_name: name.to_string(),
                min,
                max,
            };
        }
        return;
    }

    if !engine.lfo_assign_mode {
        return;
    }

    // LFO-assign mode.
    let (bound, sources) = {
        let mod_eng = engine.modulation.lock().unwrap_or_else(|e| e.into_inner());
        // What is already driving this parameter. Several sources can, and they
        // sum — an LFO and an audio band together is the point, not a mistake.
        let bound: Vec<(String, &'static str, f32, f32)> = mod_eng
            .assignments
            .get(id)
            .map(|mods| {
                mods.iter()
                    .filter_map(|m| {
                        let entry = mod_eng.sources.iter().find(|e| e.uuid == m.source_id)?;
                        Some((
                            m.source_id.clone(),
                            mod_source_short(&entry.source),
                            m.amount,
                            mod_eng.current_value_for(&m.source_id) * m.amount,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let sources: Vec<(String, &'static str, f32)> = mod_eng
            .sources
            .iter()
            .map(|e| {
                let value = mod_eng.current_value_for(&e.uuid);
                (e.uuid.clone(), mod_source_short(&e.source), value)
            })
            .collect();
        (bound, sources)
    };
    let assigned = !bound.is_empty();
    let color = if assigned {
        accent_green()
    } else {
        accent_cyan()
    };
    ui.painter().rect_stroke(
        rect.expand(2.0),
        0.0,
        egui::Stroke::new(2.0_f32, color),
        egui::StrokeKind::Outside,
    );
    let click_id = ui.make_persistent_id(("lfo_map_click", id));
    let resp = ui.interact(rect, click_id, egui::Sense::click());
    // egui 0.36 replaced `popup_below_widget` + `Memory::toggle_popup` with the
    // `Popup` builder; `from_toggle_button_response` folds the click-to-toggle
    // bookkeeping in and keys the popup off the response's own persistent id.
    egui::Popup::from_toggle_button_response(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            use rustjay_core::modulation::ModulationSource;
            use rustjay_core::routing::FftBand;

            ui.set_min_width(170.0);
            // Eight bands plus every existing source runs off the screen on a
            // laptop; the popup has to carry its own scroll.
            egui::ScrollArea::vertical()
                .max_height(360.0)
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("Modulate {name}"))
                            .small()
                            .strong(),
                    );

                    // Create-and-assign in one click. Without these the popup could
                    // only offer sources that already existed, so binding an LFO meant
                    // going to the Modulation window first, making one, and coming back.
                    let mut fresh: Option<ModulationSource> = None;
                    if ui.button("+ New LFO").clicked() {
                        fresh = Some(ModulationSource::LFO {
                            waveform: rustjay_core::modulation::LFOWaveform::Sine,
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
                    }
                    // The analyser's own eight bands, so this picker and the routing
                    // grid offer the same vocabulary.
                    for band in FftBand::all() {
                        if ui.button(format!("+ Audio · {}", band.name())).clicked() {
                            fresh = Some(ModulationSource::audio_from_band(*band));
                        }
                    }
                    // The beat tracker's sources. A hit is a trigger, a gate on
                    // each onset, beat or bar: what a pad or an envelope wants. A
                    // level follows one instrument as a band follows its range.
                    use rustjay_core::modulation::{Stem, TriggerSource};
                    let hits = [Stem::Kick, Stem::Snare, Stem::Hats, Stem::Bass]
                        .map(|s| (s.name(), TriggerSource::Onset(s)))
                        .into_iter()
                        .chain([
                            ("Beat", TriggerSource::Beat),
                            ("Bar", TriggerSource::Downbeat),
                        ]);
                    ui.horizontal_wrapped(|ui| {
                        for (name, source) in hits {
                            if ui
                                .button(format!("+ Hit · {name}"))
                                .on_hover_text(
                                    "Fires on each one: presses a pad, opens an envelope",
                                )
                                .clicked()
                            {
                                fresh = Some(ModulationSource::audio_trigger(Some(source)));
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        for stem in Stem::ALL {
                            if ui
                                .button(format!("+ Level · {}", stem.name()))
                                .on_hover_text("Follows its loudness, like a band: never fires")
                                .clicked()
                            {
                                fresh = Some(ModulationSource::audio_stem(stem));
                            }
                        }
                    });
                    if let Some(source) = fresh {
                        let mut mod_eng =
                            engine.modulation.lock().unwrap_or_else(|e| e.into_inner());
                        let uuid = mod_eng.add_source(source);
                        mod_eng.assign(id, &uuid, 0.5, None);
                    }

                    if !sources.is_empty() {
                        ui.separator();
                        ui.label(egui::RichText::new("Existing").small().weak());
                    }
                    for (uuid, ty, value) in &sources {
                        // Short uuids (`lfo_0`) would all truncate to the same prefix.
                        let tag = short_tag(uuid);
                        let resp = ui.button(format!("+ {ty} {tag}"));
                        light_chip(ui, resp.rect, *value);
                        if resp.clicked() {
                            let mut mod_eng =
                                engine.modulation.lock().unwrap_or_else(|e| e.into_inner());
                            mod_eng.assign(id, uuid, 0.5, None);
                        }
                    }
                    // What is driving this parameter now. Several sources sum, so the
                    // stack has to be visible — otherwise a second one looks like it
                    // replaced the first rather than adding to it.
                    if assigned {
                        ui.separator();
                        ui.label(egui::RichText::new("Driving this").small().weak());
                        let mut drop: Option<String> = None;
                        for (uuid, ty, amount, contribution) in &bound {
                            ui.horizontal(|ui| {
                                let tag = short_tag(uuid);
                                let resp = ui.label(
                                    egui::RichText::new(format!("{ty} {tag}  ×{amount:.2}"))
                                        .small(),
                                );
                                light_chip(ui, resp.rect, *contribution);
                                if ui
                                    .small_button("✖")
                                    .on_hover_text("Stop this one driving the parameter")
                                    .clicked()
                                {
                                    drop = Some(uuid.clone());
                                }
                            });
                        }
                        if let Some(uuid) = drop {
                            let mut mod_eng =
                                engine.modulation.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(mods) = mod_eng.assignments.get_mut(id) {
                                mods.retain(|m| m.source_id != uuid);
                            }
                        }
                        if bound.len() > 1
                            && ui
                                .button(egui::RichText::new("× Clear all").small())
                                .clicked()
                        {
                            let mut mod_eng =
                                engine.modulation.lock().unwrap_or_else(|e| e.into_inner());
                            mod_eng.assignments.remove(id);
                        }
                    }
                });
        });
}

/// Light a chip with a source's live output: filled from the left by the
/// magnitude, `signal` above zero and `cool` below. The popup is only drawn
/// while open, and the value is a lookup the tick already made.
fn light_chip(ui: &egui::Ui, rect: egui::Rect, value: f32) {
    use crate::egui_theme::colors::{cool, signal};
    let w = rect.width() * value.abs().min(1.0);
    if w < 0.5 {
        return;
    }
    let color = if value > 0.0 { signal() } else { cool() };
    ui.painter().rect_filled(
        rect.with_max_x(rect.min.x + w),
        2.0,
        color.gamma_multiply(0.3),
    );
}

/// A tag short enough to sit in a button but still telling two sources apart.
///
/// Truncating to four characters made every default LFO read `lfo_`.
fn short_tag(uuid: &str) -> &str {
    if uuid.len() <= 8 { uuid } else { &uuid[..6] }
}

/// Short label for a modulation source, used by the LFO-assign popup.
fn mod_source_short(src: &rustjay_core::modulation::ModulationSource) -> &'static str {
    use rustjay_core::modulation::ModulationSource as S;
    match src {
        S::LFO { .. } => "LFO",
        S::AudioBand { .. } => "Audio",
        S::AudioTrigger { .. } => "Trigger",
        S::AudioStem { .. } => "Stem",
        S::ADSR { .. } => "ADSR",
        S::StepSequencer { .. } => "Step",
    }
}
