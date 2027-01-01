use super::*;
use crate::ui::{UiState, theme, widgets as uiw};
use bevy_egui::egui;

pub fn window(ctx: &egui::Context, s: &mut UiState) {
    if !s.reconstruction.open {
        return;
    }
    let rev = revision(&s.terrain, &s.meta, &s.history);
    let state = &mut *s.reconstruction;
    state.load();
    let mut open = true;
    egui::Window::new("Scene reconstruction")
        .open(&mut open)
        .default_pos(egui::pos2(ctx.content_rect().center().x - 210., 76.))
        .default_size(egui::vec2(420., 530.))
        .resizable(true)
        .show(ctx, |ui| {
            ui.set_min_width(355.);
            ui.add_space(4.);
            source_controls(ui, state);
            ui.add_space(12.);
            ui.separator();
            ui.add_space(6.);
            if !state.message.is_empty() {
                ui.label(&state.message);
            }
            if state.jobs.is_empty() {
                ui.colored_label(theme::TEXT_DIM, "No reconstructions yet");
            }
            let mut resume = None;
            let mut cancel = None;
            let focus = [s.orbit.focus.x, s.orbit.focus.z];
            egui::ScrollArea::vertical().max_height(300.).show(ui, |ui| {
                for (k, j) in state.jobs.iter().enumerate() {
                    ui.push_id(&j.id, |ui| {
                        let active = k == 0 && state.worker.is_some();
                        let stage = if !active && !j.ready() && j.error.is_none() {
                            "Interrupted"
                        } else {
                            &j.stage
                        };
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(egui::RichText::new(j.source.file_name().unwrap_or_default().to_string_lossy()).strong()).truncate());
                            ui.colored_label(theme::TEXT_DIM, stage);
                        });
                        if active {
                            ui.add(egui::ProgressBar::new(j.progress as f32 * 0.01).show_percentage());
                            if uiw::small_button(ui, "Cancel").clicked() {
                                cancel = Some(j.id.clone());
                            }
                        } else if j.ready() {
                            review_plan(ui, j);
                            ui.horizontal(|ui| {
                                ui.label("Origin");
                                for (v, label) in state.origin.iter_mut().zip(["X ", "Z "]) {
                                    ui.add(egui::DragValue::new(v).prefix(label).speed(0.25));
                                }
                                if uiw::small_button(ui, "Use focus").clicked() {
                                    state.origin = focus;
                                }
                            });
                            ui.horizontal(|ui| {
                                if uiw::button(ui, "Apply scene").on_hover_text("Level and paint the patch, place objects and set sunlight in one undo step.").clicked() {
                                    state.apply = Some((j.id.clone(), rev.clone(), state.origin));
                                }
                                if state.comparing.is_none() && uiw::small_button(ui, "Compare render").on_hover_text("Compare the scene at this origin with the first keyframe. Restores your camera and exposure.").clicked() {
                                    state.compare = Some(json!({"job":j.id,"origin":state.origin}));
                                }
                            });
                        } else {
                            if let Some(err) = &j.error {
                                ui.colored_label(theme::WARN, err);
                            }
                            let label = if j.provider == Provider::Chatgpt {"Resume with ChatGPT"} else {"Resume"};
                            if state.worker.is_none() && uiw::small_button(ui, label).clicked() {
                                resume = Some(j.id.clone());
                            }
                        }
                        ui.add_space(12.);
                    });
                }
            });
            if let Some(id) = cancel {
                let _ = state.cancel(&id);
            }
            if let Some(id) = resume && let Err(e) = state.resume(&id, true) {
                state.message = e;
            }
        });
    state.open = open;
}

fn source_controls(ui: &mut egui::Ui, state: &mut Workspace) {
    ui.horizontal(|ui| {
        if uiw::button(ui, "Choose footage").clicked() {
            let file = rfd::FileDialog::new()
                .add_filter(
                    "Image or video",
                    &[
                        "png", "jpg", "jpeg", "webp", "mov", "mp4", "m4v", "mkv", "webm", "avi",
                    ],
                )
                .pick_file();
            if file.is_some() {
                state.input = file;
            }
        }
        let name = state
            .input
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|p| p.to_str())
            .unwrap_or("No file selected");
        ui.add(egui::Label::new(name).truncate());
    });
    ui.add_space(10.);
    uiw::segmented(ui, &mut state.chat, &[(false, "Local"), (true, "ChatGPT")]);
    if vision::helper().is_some() {
        ui.checkbox(&mut state.apple, "Refine masks with Apple Vision");
    }
    if state.chat {
        ui.label("Sends the first keyframe to GPT-6.3 Astra using your ChatGPT allowance.");
        if state.login.is_none() && uiw::small_button(ui, "Sign in with ChatGPT").clicked() {
            state.login = Some(std::thread::spawn(provider::login));
        }
        if state.login.is_some() {
            ui.label("Complete sign-in in your browser.");
        }
    }
    ui.add_space(10.);
    let enabled =
        state.worker.is_none() && state.input.is_some() && (!state.chat || state.login.is_none());
    ui.add_enabled_ui(enabled, |ui| {
        if uiw::primary_button_fit(ui, "Reconstruct").clicked()
            && let Some(input) = state.input.clone()
        {
            let provider = if state.chat {
                Provider::Chatgpt
            } else {
                Provider::Local
            };
            if let Err(e) = state.start(&input, provider, state.apple) {
                state.message = e;
            }
        }
    });
}

fn review_plan(ui: &mut egui::Ui, j: &Job) {
    let Some(plan) = &j.plan else { return };
    ui.label(format!(
        "{} objects · {} keyframes · {:.2} s",
        plan.items.len(),
        j.frames.len(),
        j.elapsed_ms as f32 / 1000.
    ));
    ui.collapsing("Review geometry", |ui| {
        for i in &plan.items {
            ui.label(format!(
                "{}   {:.2} m wide · {:.2} m away",
                i.label, i.size[0], i.depth
            ));
        }
        ui.label("Assumes a level camera at 1.6 m. Object thickness is inferred.");
    });
    if let Some(a) = &j.audit
        && !a.overlapping_bounds.is_empty()
    {
        ui.colored_label(
            theme::WARN,
            format!(
                "{} footprint overlaps to review",
                a.overlapping_bounds.len()
            ),
        );
    }
}
