use std::{env, ffi::OsString};

use eframe::egui::{
    self, Align, Button, CentralPanel, Context, Frame, Id, Layout, Modal, ProgressBar, RichText,
    ScrollArea, ThemePreference, Ui, ViewportBuilder,
};
use vibecord_update::{Progress, Updater};

use crate::{
    error::{InstallerError, WorkerError},
    state::{Activity, Confirmation, Event, Installation, Notice, Primary, State, step_text},
    worker::Worker,
};

const TITLE: &str = "vibecord installer";
const APP_ID: &str = "vibecord-installer";
const WINDOW_SIZE: [f32; 2] = [540.0, 520.0];
const MINIMUM_SIZE: [f32; 2] = [420.0, 360.0];
const BUTTON_SIZE: [f32; 2] = [120.0, 32.0];
const ERROR_HEIGHT: f32 = 180.0;
const SPACING: f32 = 12.0;

struct App {
    state: State,
    worker: Worker,
}

impl App {
    fn new(context: &Context, updater: Updater) -> Result<Self, WorkerError> {
        let repaint = context.clone();
        let worker = Worker::spawn(updater, move || repaint.request_repaint())?;

        let mut app = Self {
            state: State::new(cfg!(windows)),
            worker,
        };

        app.dispatch(Event::Refresh);
        Ok(app)
    }

    fn dispatch(&mut self, event: Event) {
        for request in self.state.apply(event) {
            self.worker.request(request);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, _context: &Context, _frame: &mut eframe::Frame) {
        while let Some(event) = self.worker.next_event() {
            self.dispatch(event);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let mut events = Vec::new();

        CentralPanel::default_margins().show(ui, |ui| {
            ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| draw(ui, &self.state, &mut events));
        });

        if let Some(confirmation) = self.state.confirmation {
            confirm(ui.ctx(), confirmation, &mut events);
        }

        for event in events {
            self.dispatch(event);
        }
    }
}

fn button(ui: &mut Ui, enabled: bool, label: &str) -> bool {
    ui.add_enabled(enabled, Button::new(label).min_size(BUTTON_SIZE.into()))
        .clicked()
}

fn theme_choice(ui: &mut Ui) {
    let mut preference = ui.options(|options| options.theme_preference);
    let choices = [
        (ThemePreference::Dark, "Dark"),
        (ThemePreference::Light, "Light"),
        (ThemePreference::System, "System"),
    ];

    for (choice, label) in choices {
        if ui
            .selectable_value(&mut preference, choice, label)
            .clicked()
        {
            ui.ctx().set_theme(preference);
        }
    }
}

fn primary_button(ui: &mut Ui, enabled: bool, label: &str) -> bool {
    let selection = ui.visuals().selection;
    let text = RichText::new(label).strong().color(selection.stroke.color);

    let button = Button::new(text)
        .fill(selection.bg_fill)
        .min_size(BUTTON_SIZE.into());

    ui.add_enabled(enabled, button).clicked()
}

fn draw(ui: &mut Ui, state: &State, events: &mut Vec<Event>) {
    ui.horizontal(|ui| {
        ui.heading("vibecord");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            theme_choice(ui);
        });
    });
    ui.add_space(SPACING);

    versions(ui, state, events);
    ui.add_space(SPACING);

    actions(ui, state, events);
    ui.add_space(SPACING);

    activity(ui, state, events);
    notice(ui, state);
    failure(ui, state, events);
}

fn versions(ui: &mut Ui, state: &State, events: &mut Vec<Event>) {
    Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());

        ui.horizontal(|ui| {
            ui.strong("Installed:");

            match &state.installation {
                None => {
                    ui.spinner();
                }

                Some(Installation::Missing) => {
                    ui.label("not installed");
                }

                Some(Installation::Present(Some(commit))) => {
                    ui.monospace(commit.short());
                }

                Some(Installation::Present(None)) => {
                    ui.label("version unknown");
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.strong("Newest:");

            match &state.newest {
                _ if state.looking_up => {
                    ui.spinner();
                }

                Some(release) => {
                    ui.monospace(release.commit.short());
                    ui.label(&release.summary);
                }

                None => {
                    ui.label("unknown");
                }
            }
        });

        if ui
            .add_enabled(state.can_refresh(), Button::new("Check again").small())
            .clicked()
        {
            events.push(Event::Refresh);
        }
    });
}

fn actions(ui: &mut Ui, state: &State, events: &mut Vec<Event>) {
    ui.horizontal_wrapped(|ui| {
        let primary = match state.primary() {
            Primary::Install => "Install",
            Primary::Update => "Update",
            Primary::Reinstall => "Reinstall",
        };

        if primary_button(ui, state.can_install(), primary) {
            events.push(Event::InstallPressed);
        }

        if state.can_go_back() && button(ui, true, "Go back") {
            events.push(Event::GoBackPressed);
        }

        if state.is_installed() {
            if button(ui, state.can_use_installation(), "Start Discord") {
                events.push(Event::StartPressed);
            }

            if button(ui, state.can_use_installation(), "Uninstall…") {
                events.push(Event::UninstallPressed);
            }
        }
    });

    if state.is_installed() {
        match &state.previous {
            Some(Ok(commit)) => {
                ui.label(format!(
                    "Go back builds and installs {}, the version replaced last.",
                    commit.short()
                ));
            }

            Some(Err(reason)) => {
                ui.label(format!("Going back is not offered: {reason}."));
            }

            None => {}
        }
    }

    if state.installation == Some(Installation::Missing) && state.activity == Activity::Idle {
        ui.label(
            "vibecord is built on this computer, for its processor. The first build takes several minutes.",
        );
    }
}

fn activity(ui: &mut Ui, state: &State, events: &mut Vec<Event>) {
    let waiting = |ui: &mut Ui, text: &str| {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(text);
        });
    };

    match &state.activity {
        Activity::Idle => {}
        Activity::Uninstalling => waiting(ui, "Uninstalling"),
        Activity::Starting => waiting(ui, "Starting Discord"),

        Activity::Installing {
            progress,
            cancelling,
        } => {
            let step = progress
                .as_ref()
                .map_or_else(|| "Preparing".to_owned(), step_text);

            match progress {
                Some(Progress::Downloading {
                    received,
                    total: Some(total),
                }) if *total > 0 => {
                    ui.label(step);
                    ui.add(
                        ProgressBar::new((*received as f64 / *total as f64) as f32)
                            .show_percentage(),
                    );
                }

                _ => waiting(ui, &step),
            }

            ui.label("A first build takes several minutes. Closing this window cancels the build.");

            let label = if *cancelling { "Cancelling" } else { "Cancel" };

            ui.horizontal(|ui| {
                if button(ui, state.can_cancel(), label) {
                    events.push(Event::CancelPressed);
                }
            });
        }
    }
}

fn notice(ui: &mut Ui, state: &State) {
    let Some(notice) = state.notice else {
        return;
    };

    ui.label(match notice {
        Notice::Installed => {
            "vibecord is installed. If Discord is open, restart it to use this version."
        }

        Notice::WentBack => {
            "The earlier version is installed, and automatic updates skip the one you left. If Discord is open, restart it."
        }

        Notice::Cancelled => "The build was cancelled.",
        Notice::Uninstalled => "vibecord was uninstalled.",
        Notice::Started => "Discord is starting through vibecord.",
    });
}

fn failure(ui: &mut Ui, state: &State, events: &mut Vec<Event>) {
    let Some(failure) = &state.failure else {
        return;
    };

    ui.add_space(SPACING);
    ui.label(
        RichText::new("Something went wrong")
            .strong()
            .color(ui.visuals().error_fg_color),
    );

    Frame::group(ui.style()).show(ui, |ui| {
        ScrollArea::vertical()
            .id_salt("failure")
            .max_height(ERROR_HEIGHT)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(&failure.text).monospace()).wrap());
            });
    });

    ui.horizontal_wrapped(|ui| {
        if button(ui, state.activity == Activity::Idle, "Retry") {
            events.push(Event::RetryPressed);
        }

        if button(ui, true, "Copy") {
            ui.ctx().copy_text(failure.text.clone());
        }

        if button(ui, true, "Dismiss") {
            events.push(Event::Dismissed);
        }
    });
}

fn confirm(context: &Context, confirmation: Confirmation, events: &mut Vec<Event>) {
    let (title, explanation, accept) = match confirmation {
        Confirmation::Uninstall => (
            "Uninstall vibecord?",
            "Removes the installed vibecord and its build files. Discord itself and your vibecord settings stay.",
            "Uninstall",
        ),
        Confirmation::TemporaryTrust => (
            "Trust a temporary certificate?",
            "To start Discord, vibecord adds a new certificate authority to your Windows user's trusted roots. Other apps of yours may trust it too. It is removed when Discord exits.",
            "Trust and start",
        ),
    };

    let response = Modal::new(Id::unique("confirmation")).show(context, |ui| {
        ui.set_max_width(MINIMUM_SIZE[0] - 4.0 * SPACING);
        ui.heading(title);
        ui.label(explanation);
        ui.add_space(SPACING);

        ui.horizontal(|ui| {
            if button(ui, true, accept) {
                events.push(Event::Confirmed);
            }

            if button(ui, true, "Cancel") {
                events.push(Event::Declined);
            }
        });
    });

    if response.should_close() {
        events.push(Event::Declined);
    }
}

fn display_available(variable: impl Fn(&str) -> Option<OsString>) -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]
        .iter()
        .any(|name| variable(name).is_some_and(|value| !value.is_empty()))
}

pub fn run() -> Result<(), InstallerError> {
    if cfg!(target_os = "linux") && !display_available(|name| env::var_os(name)) {
        return Err(InstallerError::NoDisplay);
    }

    let updater = Updater::new()?;
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_app_id(APP_ID)
            .with_inner_size(WINDOW_SIZE)
            .with_min_inner_size(MINIMUM_SIZE),
        ..Default::default()
    };

    eframe::run_native(
        TITLE,
        options,
        Box::new(|context| Ok(Box::new(App::new(&context.egui_ctx, updater)?))),
    )
    .map_err(InstallerError::Window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_is_any_non_empty_display_variable() {
        assert!(!display_available(|_| None));
        assert!(!display_available(|_| Some("".into())));
        assert!(display_available(
            |name| (name == "DISPLAY").then(|| ":0".into())
        ));
    }
}
