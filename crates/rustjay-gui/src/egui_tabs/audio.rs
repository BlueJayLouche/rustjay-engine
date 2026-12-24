//! Audio tab — device selection, analysis settings, FFT monitor, tempo/sync, routing.

use crate::egui_control_gui::EguiControlGui;
use crate::egui_theme::colors::*;
use rustjay_core::{AudioCommand, SyncSource, TRACKER_BUTTONS};

/// One labelled level bar (0–1) with its value, and an onset lamp before it
/// when `lamp` is given (0 dark, 1 just hit).
fn meter_row(ui: &mut egui::Ui, name: &str, color: egui::Color32, value: f32, lamp: Option<f32>) {
    let gap = 6.0;
    ui.horizontal(|ui| {
        // The value's width, and the spacing egui puts before it.
        let val_col = 34.0 + ui.spacing().item_spacing.x;
        ui.add_space(4.0);
        if let Some(lit) = lamp {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            let fill = bg_widget().lerp_to_gamma(color, lit.clamp(0.0, 1.0));
            ui.painter().circle_filled(rect.center(), 4.0, fill);
        }
        ui.colored_label(color, name);
        ui.add_space(4.0);
        // Measured after the label, so the bar takes only what is actually
        // left — and capped, which is the part that matters. Inside an
        // auto-sizing window `available_width` is not the window's width but
        // the largest egui would allow, so a bar sized from it alone asks for
        // the whole screen and the window opens at full width. The cap gives
        // the row an intrinsic size; it still shrinks when the window is made
        // narrower.
        let bar_w = (ui.available_width() - val_col - gap).clamp(20.0, 220.0);
        let rect = ui.available_rect_before_wrap();
        let bar_rect = egui::Rect::from_min_size(
            egui::pos2(rect.min.x, rect.min.y + 3.0),
            egui::vec2(bar_w * value.clamp(0.0, 1.0), 11.0),
        );
        let bg_rect = egui::Rect::from_min_size(
            egui::pos2(rect.min.x, rect.min.y + 3.0),
            egui::vec2(bar_w, 11.0),
        );
        ui.painter().rect_filled(bg_rect, 2.0, bg_widget());
        if bar_rect.width() > 0.5 {
            ui.painter().rect_filled(bar_rect, 2.0, color);
        }
        ui.allocate_rect(bg_rect, egui::Sense::hover());
        ui.add_space(gap);
        ui.colored_label(color, format!("{:.2}", value));
    });
}

/// Each source's onset lamp at `now` (seconds): 1 when its onset count moved
/// since the last frame, fading over ~120 ms. `seen` keeps each count and when
/// it last moved; the first sight of a count lights nothing.
fn onset_lamps(seen: &mut [Option<(u32, f64)>; 6], onsets: [u32; 6], now: f64) -> [f32; 6] {
    std::array::from_fn(|i| {
        let (count, at) = *seen[i].get_or_insert((onsets[i], f64::NEG_INFINITY));
        if count != onsets[i] {
            seen[i] = Some((onsets[i], now));
            return 1.0;
        }
        (-(now - at) / 0.12).exp() as f32
    })
}

impl EguiControlGui {
    /// The beat tracker's grid (a wheel through the beat, a dot per beat of
    /// the bar), and each source's level with a lamp lit by its onsets.
    fn build_beat_and_sources(&mut self, ui: &mut egui::Ui) {
        let (levels, onsets, phase, beat_in_bar, confidence, mut onset_model) = {
            let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            let a = &state.audio;
            (
                a.source_levels,
                a.source_onsets,
                a.beat_phase,
                a.beat_in_bar,
                a.tempo_confidence,
                a.onset_model,
            )
        };
        let running = confidence > 0.0;
        let hand = if confidence >= rustjay_core::STABLE_CONFIDENCE {
            accent_green()
        } else {
            accent_amber()
        };
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
            let (c, r) = (rect.center(), 12.0);
            ui.painter()
                .circle_stroke(c, r, egui::Stroke::new(1.5, border()));
            if running {
                let a = std::f32::consts::TAU * phase - std::f32::consts::FRAC_PI_2;
                let tip = c + r * egui::vec2(a.cos(), a.sin());
                ui.painter()
                    .line_segment([c, tip], egui::Stroke::new(2.0, hand));
            }
            ui.add_space(8.0);
            for beat in 0..4u8 {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                let fill = match (running && beat == beat_in_bar, beat) {
                    (true, 0) => accent_red(),
                    (true, _) => hand,
                    _ => bg_widget(),
                };
                ui.painter()
                    .circle_filled(rect.center(), if beat == 0 { 6.0 } else { 5.0 }, fill);
            }
        });
        let now = ui.input(|i| i.time);
        let lamps = ui.make_persistent_id("audio_onset_lamps");
        let lit = ui.data_mut(|d| onset_lamps(d.get_temp_mut_or_default(lamps), onsets, now));
        let sources = [
            ("Kick", alert()),
            ("Snare", amber()),
            ("Hats", cool()),
            ("Bass", signal()),
            ("Other", text_secondary()),
            ("Mix", text_primary()),
        ];
        for (i, (name, color)) in sources.into_iter().enumerate() {
            meter_row(ui, name, color, levels[i], Some(lit[i]));
        }
        let switched = ui
            .checkbox(&mut onset_model, "Onset model")
            .on_hover_text(
                "Kick, Snare, Hats and Bass onsets from the learned model instead of the \
                 frequency bands. On house its Kick fires on bass notes far less; on other \
                 music it can miss most kicks.",
            )
            .changed();
        if switched {
            let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            state.audio.onset_model = onset_model;
        }
    }

    pub(crate) fn build_audio_tab(&mut self, ui: &mut egui::Ui) {
        let (mut enabled, mut amplitude, mut smoothing, fft, volume, selected_device) = {
            let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            (
                state.audio.enabled,
                state.audio.amplitude,
                state.audio.smoothing,
                state.audio.fft,
                state.audio.volume,
                state.audio.selected_device.clone(),
            )
        };

        // ── Input Device ──────────────────────────────────────────────────────
        egui::CollapsingHeader::new("🎤 Input Device")
            .default_open(true)
            .show(ui, |ui| {
                if ui.button("🔄 Refresh Audio Devices").clicked() {
                    let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                    state.audio_command = AudioCommand::RefreshDevices;
                }
                ui.add_space(8.0);

                if !self.audio_devices.is_empty() {
                    let device_names: Vec<&str> =
                        self.audio_devices.iter().map(|s| s.as_str()).collect();
                    if let Some(ref current) = selected_device
                        && let Some(idx) = self.audio_devices.iter().position(|d| d == current)
                    {
                        self.selected_audio_device = idx;
                    }
                    egui::ComboBox::from_id_salt("audio_dev")
                        .width(240.0)
                        .selected_text(
                            device_names
                                .get(self.selected_audio_device)
                                .copied()
                                .unwrap_or("?"),
                        )
                        .show_ui(ui, |ui| {
                            for (i, name) in device_names.iter().enumerate() {
                                if ui
                                    .selectable_label(self.selected_audio_device == i, *name)
                                    .clicked()
                                {
                                    self.selected_audio_device = i;
                                    let device_name = self.audio_devices.get(i).cloned();
                                    let mut state =
                                        self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                                    state.audio_command =
                                        AudioCommand::SelectDevice(device_name.unwrap_or_default());
                                }
                            }
                        });
                    if let Some(ref device) = selected_device {
                        ui.label(format!("Active: {}", device));
                    }
                } else {
                    ui.label(
                        egui::RichText::new("No audio devices found. Click Refresh.")
                            .color(text_secondary()),
                    );
                }

                ui.add_space(8.0);
                if ui.checkbox(&mut enabled, "Enable Audio Analysis").changed() {
                    let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                    state.audio.enabled = enabled;
                    state.audio_command = if enabled {
                        AudioCommand::Start
                    } else {
                        AudioCommand::Stop
                    };
                }
            });

        ui.add_space(8.0);

        // ── Analysis Settings ─────────────────────────────────────────────────
        if enabled {
            egui::CollapsingHeader::new("🔧 Analysis Settings")
                .default_open(true)
                .show(ui, |ui| {
                    let (mut normalize, mut pink_noise, current_fft_size) = {
                        let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                        (
                            state.audio.normalize,
                            state.audio.pink_noise_shaping,
                            state.audio.fft_size,
                        )
                    };

                    ui.label("Amplitude");
                    if ui
                        .add(egui::Slider::new(&mut amplitude, 0.1..=5.0).trailing_fill(true))
                        .changed()
                    {
                        let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.audio.amplitude = amplitude;
                    }

                    ui.horizontal(|ui| {
                        ui.label("Smoothing");
                        ui.label(
                            egui::RichText::new("(0 = instant, 0.99 = very slow)")
                                .size(11.0)
                                .color(text_secondary()),
                        );
                    });
                    if ui
                        .add(egui::Slider::new(&mut smoothing, 0.0..=0.95).trailing_fill(true))
                        .changed()
                    {
                        let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.audio.smoothing = smoothing.clamp(0.0, 0.99);
                    }

                    {
                        use rustjay_audio::{FFT_SIZE_LABELS, FFT_SIZES};
                        let mut selected_idx = FFT_SIZES
                            .iter()
                            .position(|&s| s == current_fft_size)
                            .unwrap_or(2);
                        ui.label("FFT Size");
                        egui::ComboBox::from_id_salt("fft_size")
                            .width(120.0)
                            .selected_text(FFT_SIZE_LABELS[selected_idx])
                            .show_ui(ui, |ui| {
                                for (i, label) in FFT_SIZE_LABELS.iter().enumerate() {
                                    if ui.selectable_label(selected_idx == i, *label).clicked() {
                                        selected_idx = i;
                                    }
                                }
                            });
                        if let Some(&new_size) = FFT_SIZES.get(selected_idx)
                            && new_size != current_fft_size
                        {
                            let mut state =
                                self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                            state.audio.fft_size = new_size;
                            state.audio_command = AudioCommand::SetFftSize(new_size);
                        }
                    }

                    if ui.checkbox(&mut normalize, "Normalize Bands").changed() {
                        let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.audio.normalize = normalize;
                    }
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("(Auto-gain across all bands)")
                                .size(11.0)
                                .color(text_secondary()),
                        );
                    });

                    if ui
                        .checkbox(&mut pink_noise, "+3dB/Octave Shaping")
                        .changed()
                    {
                        let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.audio.pink_noise_shaping = pink_noise;
                    }
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("(Compensates for pink noise spectrum)")
                                .size(11.0)
                                .color(text_secondary()),
                        );
                    });
                });

            ui.add_space(8.0);

            // ── Tempo & Sync ──────────────────────────────────────────────────
            egui::CollapsingHeader::new("⏱ Tempo & Sync")
                .default_open(true)
                .show(ui, |ui| {
                    let mut sync_source = {
                        let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.sync_source
                    };

                    let sources: &[(&str, SyncSource)] = &[
                        ("Audio / Tap Tempo", SyncSource::Audio),
                        #[cfg(feature = "link")]
                        ("Ableton Link", SyncSource::AbletonLink),
                        #[cfg(feature = "prodj")]
                        ("ProDJ Link", SyncSource::ProDj),
                    ];

                    for &(label, variant) in sources {
                        if ui.radio_value(&mut sync_source, variant, label).changed() {
                            let mut state =
                                self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                            state.sync_source = variant;
                            #[cfg(feature = "link")]
                            {
                                state.link_command = if variant == SyncSource::AbletonLink {
                                    rustjay_core::LinkCommand::Enable
                                } else {
                                    rustjay_core::LinkCommand::Disable
                                };
                            }
                            #[cfg(feature = "prodj")]
                            {
                                state.prodj_command = if variant == SyncSource::ProDj {
                                    rustjay_core::ProDjCommand::Start
                                } else {
                                    rustjay_core::ProDjCommand::Stop
                                };
                            }
                        }
                    }

                    ui.add_space(8.0);

                    match sync_source {
                        SyncSource::Audio => {
                            let (bpm, tap_info, confidence, hand_locked, mut model, mapping) = {
                                let state =
                                    self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                                (
                                    state.audio.bpm,
                                    state.audio.tap_tempo_info.clone(),
                                    state.audio.tempo_confidence,
                                    state.audio.tempo_hand_locked,
                                    state.audio.model,
                                    // MIDI learn and OSC copy target the buttons
                                    // (`TRACKER_BUTTONS`), which then don't act.
                                    state.midi_learn_mode || state.osc_copy_mode,
                                )
                            };
                            // Each button's rect, in `TRACKER_BUTTONS` order.
                            let mut rects = [egui::Rect::NOTHING; 6];
                            // Sure enough to snap LFOs to: green; running: amber.
                            let sure = if confidence >= rustjay_core::STABLE_CONFIDENCE {
                                accent_green()
                            } else if confidence > 0.0 {
                                accent_amber()
                            } else {
                                text_secondary()
                            };
                            let mut command = None;
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!("BPM: {:.1}", bpm)).color(sure),
                                )
                                .on_hover_text(format!("Tempo confidence {confidence:.2}"));
                                // Lit only for a hand lock: the tracker's own
                                // hold ends in a long silence, and clicking it
                                // would release it.
                                let lock = ui.selectable_label(hand_locked, "LOCK").on_hover_text(
                                    "Hold this tempo through breakdowns and silence, until you \
                                     click again",
                                );
                                rects[0] = lock.rect;
                                if lock.clicked() && !mapping {
                                    command = Some(AudioCommand::Lock(!hand_locked));
                                }
                                for (i, label, cmd, tip) in [
                                    (1, "×2", AudioCommand::DoubleTempo, "Double the tempo"),
                                    (2, "÷2", AudioCommand::HalveTempo, "Halve the tempo"),
                                    (3, "SYNC", AudioCommand::Resync, "The beat is now"),
                                    (
                                        4,
                                        "1",
                                        AudioCommand::DownbeatNow,
                                        "The nearest beat is the 1",
                                    ),
                                ] {
                                    let button = ui.button(label).on_hover_text(tip);
                                    rects[i] = button.rect;
                                    if button.clicked() && !mapping {
                                        command = Some(cmd);
                                    }
                                }
                            });
                            let switched = ui
                                .checkbox(&mut model, "Beat model")
                                .on_hover_text(
                                    "Track the beat with the learned model instead of the \
                                     spectral flux: better on steady four-on-the-floor dance \
                                     music, worse on tempo changes and odd meters",
                                )
                                .changed();
                            if command.is_some() || switched {
                                let mut state =
                                    self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                                state.audio.model = model;
                                if let Some(cmd) = command {
                                    state.audio_command = cmd;
                                }
                            }
                            ui.horizontal(|ui| {
                                let tap = ui.button(egui::RichText::new("TAP").strong().size(16.0));
                                rects[5] = tap.rect;
                                if tap.clicked() && !mapping {
                                    self.handle_tap_tempo();
                                }
                                ui.label(
                                    egui::RichText::new(&tap_info)
                                        .size(11.0)
                                        .color(text_secondary()),
                                );
                            });
                            if mapping {
                                let mut state =
                                    self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                                for (rect, (path, name)) in rects.into_iter().zip(TRACKER_BUTTONS) {
                                    crate::apply_param_map_overlay(
                                        ui, &mut state, rect, path, name, path, 0.0, 1.0,
                                    );
                                }
                            }
                        }

                        #[cfg(feature = "link")]
                        SyncSource::AbletonLink => {
                            let (link_peers, link_bpm, link_phase, link_quantum, link_playing) = {
                                let state =
                                    self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                                (
                                    state.link.num_peers,
                                    state.link.bpm,
                                    state.link.beat_phase,
                                    state.link.quantum,
                                    state.link.is_playing,
                                )
                            };
                            ui.label(format!(
                                "BPM: {:.2}  |  Peers: {}  |  Playing: {}",
                                link_bpm,
                                link_peers,
                                if link_playing { "Yes" } else { "No" }
                            ));
                            ui.label("Beat phase");
                            let progress = egui::ProgressBar::new(link_phase)
                                .text(format!("{:.0}%", link_phase * 100.0))
                                .desired_width(200.0);
                            ui.add(progress);
                            let mut quantum_f32 = link_quantum as f32;
                            if ui
                                .add(
                                    egui::Slider::new(&mut quantum_f32, 1.0..=16.0)
                                        .text("Quantum")
                                        .trailing_fill(true),
                                )
                                .changed()
                            {
                                let mut state =
                                    self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                                state.link.quantum = quantum_f32 as f64;
                                state.link_command =
                                    rustjay_core::LinkCommand::SetQuantum(quantum_f32 as f64);
                            }
                        }

                        #[cfg(feature = "prodj")]
                        SyncSource::ProDj => {
                            let (prodj_devices, prodj_master_bpm, prodj_artist, prodj_title) = {
                                let state =
                                    self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                                (
                                    state.prodj.devices.clone(),
                                    state.prodj.master_bpm,
                                    state.prodj.current_track_artist.clone(),
                                    state.prodj.current_track_title.clone(),
                                )
                            };
                            ui.label(format!("Master BPM: {:.2}", prodj_master_bpm));
                            if !prodj_artist.is_empty() || !prodj_title.is_empty() {
                                ui.label(format!("Track: {} - {}", prodj_artist, prodj_title));
                            }
                            if !prodj_devices.is_empty() {
                                for device in &prodj_devices {
                                    let master_tag =
                                        if device.is_master { " [MASTER]" } else { "" };
                                    let playing_tag = if device.is_playing { "▶" } else { "⏸" };
                                    ui.label(format!(
                                        "{} Deck {}: {}{} | BPM: {:.2}",
                                        playing_tag,
                                        device.device_id,
                                        device.name,
                                        master_tag,
                                        device.bpm.unwrap_or(0.0)
                                    ));
                                }
                            } else {
                                ui.label(
                                    egui::RichText::new("No devices discovered yet...")
                                        .color(text_secondary()),
                                );
                            }
                        }

                        #[allow(unreachable_patterns)]
                        _ => {
                            ui.label(
                                egui::RichText::new("Selected source is not compiled in.")
                                    .color(text_secondary()),
                            );
                        }
                    }

                    // MTC
                    #[cfg(feature = "mtc")]
                    {
                        ui.add_space(12.0);
                        ui.label(
                            egui::RichText::new("MIDI Timecode (MTC)")
                                .color(accent_cyan())
                                .strong(),
                        );
                        let (running, playing, position, source) = {
                            let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                            (
                                state.mtc.running,
                                state.mtc.playing,
                                state.mtc.position,
                                state.mtc.source_device.clone(),
                            )
                        };
                        let (status_color, status_text) = if playing {
                            (accent_green(), "Playing")
                        } else if running {
                            (accent_amber(), "Stopped")
                        } else {
                            (text_secondary(), "No signal")
                        };
                        ui.horizontal(|ui| {
                            ui.label("Status:");
                            ui.colored_label(status_color, status_text);
                        });
                        if !source.is_empty() {
                            ui.label(format!("Source: {}", source));
                        }
                        ui.label(format!(
                            "Position: {}  [{}]",
                            position,
                            position.frame_rate.name()
                        ));
                        ui.label(
                            egui::RichText::new("Listening on all MIDI ports automatically.")
                                .size(11.0)
                                .color(text_secondary()),
                        );
                    }
                });

            ui.add_space(8.0);

            // ── Beat & Sources ────────────────────────────────────────────────
            egui::CollapsingHeader::new("🎵 Beat & Sources")
                .default_open(true)
                .show(ui, |ui| self.build_beat_and_sources(ui));

            ui.add_space(8.0);

            // ── Frequency Monitor ─────────────────────────────────────────────
            egui::CollapsingHeader::new("📊 Frequency Monitor")
                .default_open(true)
                .show(ui, |ui| {
                    const BAND_NAMES: [&str; 8] = [
                        "Sub", "Bass", "Lo Mid", "Mid", "Hi Mid", "High", "V.High", "Pres",
                    ];
                    for (i, (&value, &name)) in fft.iter().zip(BAND_NAMES.iter()).enumerate() {
                        meter_row(ui, name, fft_bands()[i], value, None);
                    }

                    ui.add_space(4.0);
                    ui.label(format!("Volume: {:.2}", volume));
                });

            ui.add_space(8.0);

            // ── Audio Routing ─────────────────────────────────────────────────
            egui::CollapsingHeader::new("🔀 Audio Routing")
                .default_open(true)
                .show(ui, |ui| {
                    self.build_audio_routing_section(ui);
                });
        }
    }

    fn build_audio_routing_section(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("Audio Reactivity Routing")
                .color(accent_cyan())
                .strong(),
        );

        let (routing_enabled, _show_window, _can_add) = {
            let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            let routing = &state.audio_routing;
            (
                routing.enabled,
                routing.show_window,
                routing.matrix.can_add_route(),
            )
        };

        let mut enabled = routing_enabled;
        if ui.checkbox(&mut enabled, "Enable Audio Routing").changed() {
            let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            state.audio_routing.enabled = enabled;
            // The per-frame path this used to gate is gone; routes are ordinary
            // modulation sources now, so the switch mutes those instead. Only
            // `route_*` sources — an audio band bound by hand in the MOD popup
            // belongs to the user, not to this checkbox.
            rustjay_core::routing::set_routing_enabled(&state.modulation, enabled);
        }

        if !enabled {
            ui.label(egui::RichText::new("Audio routing is disabled").color(text_secondary()));
            return;
        }

        ui.horizontal(|ui| {
            if ui.button("Open Routing Matrix").clicked() {
                self.show_routing_window = !self.show_routing_window;
                let mut state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
                state.audio_routing.show_window = self.show_routing_window;
            }
        });

        let route_count = {
            let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            state.audio_routing.matrix.len()
        };

        if route_count > 0 {
            ui.label(format!("Active routes: {}", route_count));
            let state = self.shared_state.lock().unwrap_or_else(|e| e.into_inner());
            for (i, route) in state.audio_routing.matrix.routes().iter().enumerate() {
                if !route.enabled {
                    continue;
                }
                ui.label(format!(
                    "  {} → {} ({:.0}%)",
                    route.band.short_name(),
                    route.target.label(&state.param_descriptors),
                    route.amount * 100.0
                ));
                if i >= 3 {
                    let remaining = route_count.saturating_sub(4);
                    if remaining > 0 {
                        ui.label(
                            egui::RichText::new(format!("  ... and {} more", remaining))
                                .color(text_secondary()),
                        );
                    }
                    break;
                }
            }
        } else {
            ui.label(
                egui::RichText::new("No active routes. Click 'Open Routing Matrix' to add.")
                    .color(text_secondary()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::onset_lamps;

    #[test]
    fn an_onset_lights_its_lamp_and_it_fades() {
        let mut seen = [None; 6];
        // Opening the tab on counts that already ran lights nothing.
        assert_eq!(onset_lamps(&mut seen, [5, 0, 0, 0, 0, 9], 10.0), [0.0; 6]);
        let lit = onset_lamps(&mut seen, [6, 0, 0, 0, 0, 9], 10.5);
        assert_eq!(lit, [1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let lit = onset_lamps(&mut seen, [6, 0, 0, 0, 0, 9], 10.62);
        assert!((lit[0] - (-1.0f32).exp()).abs() < 1e-3, "{lit:?}");
        assert!(onset_lamps(&mut seen, [6, 0, 0, 0, 0, 9], 12.0)[0] < 1e-4);
    }
}
