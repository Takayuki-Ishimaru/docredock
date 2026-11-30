use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

use docredock_rust::agent_integration::{self, Client, Operation, Options};
use eframe::egui;
use serde_json::Value;

const CLIENT_NAMES: [&str; 3] = ["Claude Code", "GitHub Copilot", "Codex"];

fn packaged_cli(executable: &Path) -> Option<PathBuf> {
    let directory = executable.parent()?;
    let windows = executable
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    let installed = if windows {
        "DocRedock.Cli.exe"
    } else {
        "DocRedock.Cli"
    };
    let development = if windows {
        "docredock-rust.exe"
    } else {
        "docredock-rust"
    };
    let bundle_parent = directory
        .parent()
        .filter(|parent| directory.ends_with("MacOS") && parent.ends_with("Contents"))
        .and_then(Path::parent)
        .filter(|bundle| bundle.extension().is_some_and(|ext| ext == "app"))
        .and_then(Path::parent);
    [
        Some(directory.join(installed)),
        bundle_parent.map(|path| path.join(installed)),
        Some(directory.join(development)),
    ]
    .into_iter()
    .flatten()
    .find(|candidate| candidate.is_file())
}

pub(crate) struct Panel {
    open: bool,
    cli: Option<PathBuf>,
    selected: [bool; 3],
    auto_approve: Option<bool>,
    worker: Option<Receiver<Result<Value, String>>>,
    report: Option<Result<Value, String>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            open: false,
            cli: None,
            selected: [true; 3],
            auto_approve: None,
            worker: None,
            report: None,
        }
    }
}

impl Panel {
    pub(crate) fn open(&mut self, context: &egui::Context) {
        if self.open || self.worker.is_some() {
            return;
        }
        self.cli = std::env::current_exe()
            .ok()
            .and_then(|path| packaged_cli(&path));
        self.open = true;
        self.start(context, Operation::Status, false);
    }

    fn start(&mut self, context: &egui::Context, operation: Operation, dry_run: bool) {
        let clients: Vec<_> = Client::ALL
            .into_iter()
            .zip(self.selected)
            .filter_map(|(client, enabled)| enabled.then_some(client))
            .collect();
        if self.worker.is_some()
            || clients.is_empty()
            || operation == Operation::Install && self.cli.is_none()
        {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let cli = self.cli.clone();
        let auto_approve = if operation == Operation::Install {
            self.auto_approve
        } else {
            None
        };
        let context = context.clone();
        self.worker = Some(receiver);
        std::thread::spawn(move || {
            let result = agent_integration::configure(&Options {
                operation,
                clients: &clients,
                home: None,
                command: cli.as_deref(),
                dry_run,
                auto_approve,
            })
            .map_err(|error| error.to_string());
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll(&mut self, context: &egui::Context) {
        let Some(worker) = &self.worker else {
            return;
        };
        self.report = match worker.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => {
                Some(Err("AI連携の処理を完了できませんでした。".into()))
            }
            Err(TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(200));
                return;
            }
        };
        self.worker = None;
    }

    pub(crate) fn show(&mut self, context: &egui::Context) {
        let busy = self.worker.is_some();
        let mut action = None;
        let mut open = self.open;
        egui::Window::new("AIツール連携")
            .open(&mut open)
            .default_width(620.0)
            .show(context, |ui| {
                if self.cli.is_none() {
                    ui.label("同梱の DocRedock CLI が見つかりません。");
                }
                ui.add_enabled_ui(!busy, |ui| {
                    let mut changed = false;
                    for (selected, name) in self.selected.iter_mut().zip(CLIENT_NAMES) {
                        changed |= ui.checkbox(selected, name).changed();
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label("ツールの承認");
                        for (choice, label) in [
                            (None, "現在の設定を保持"),
                            (Some(true), "毎回の承認を省略"),
                            (Some(false), "毎回確認する"),
                        ] {
                            changed |= ui
                                .selectable_value(&mut self.auto_approve, choice, label)
                                .changed();
                        }
                    });
                    if changed {
                        self.report = None;
                    }
                    ui.add_enabled_ui(self.selected.contains(&true), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("状態を確認").clicked() {
                                action = Some((Operation::Status, false));
                            }
                            if ui
                                .add_enabled(
                                    self.cli.is_some(),
                                    egui::Button::new("設定内容を確認"),
                                )
                                .clicked()
                            {
                                action = Some((Operation::Install, true));
                            }
                            if ui
                                .add_enabled(self.cli.is_some(), egui::Button::new("設定する"))
                                .clicked()
                            {
                                action = Some((Operation::Install, false));
                            }
                            if ui.button("解除する").clicked()
                                && rfd::MessageDialog::new()
                                    .set_title("AIツール連携")
                                    .set_description(
                                        "選択中のツールから DocRedock の設定を解除しますか？",
                                    )
                                    .set_buttons(rfd::MessageButtons::YesNo)
                                    .show()
                                    == rfd::MessageDialogResult::Yes
                            {
                                action = Some((Operation::Uninstall, false));
                            }
                        });
                    });
                });
                if busy {
                    ui.spinner();
                } else if let Some(result) = &self.report {
                    match result {
                        Err(error) => {
                            ui.label(error);
                        }
                        Ok(report) => {
                            if report["dry_run"] == true {
                                ui.label("変更予定");
                            }
                            egui::ScrollArea::vertical()
                                .max_height(350.0)
                                .show(ui, |ui| {
                                    for item in report["items"].as_array().into_iter().flatten() {
                                        let field = |key| item[key].as_str().unwrap_or_default();
                                        ui.label(format!(
                                            "{}  {}  {}  {}",
                                            field("client"),
                                            field("item"),
                                            field("state"),
                                            field("action")
                                        ));
                                        ui.label(field("path"));
                                        if let Some(reason) = item["detail"].as_str() {
                                            ui.label(reason);
                                        }
                                        ui.separator();
                                    }
                                });
                        }
                    }
                }
            });
        self.open = open;
        if let Some((operation, dry_run)) = action {
            self.start(context, operation, dry_run);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn agent_setup_preserves_existing_approval_by_default() {
        assert!(Panel::default().auto_approve.is_none());
    }

    #[test]
    fn resolves_packaged_and_development_cli_without_using_path() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let gui = path.join("DocRedock.exe");
        assert!(packaged_cli(&gui).is_none());
        let development = path.join("docredock-rust.exe");
        fs::write(&development, []).unwrap();
        assert_eq!(packaged_cli(&gui), Some(development));
        let installed = path.join("DocRedock.Cli.exe");
        fs::write(&installed, []).unwrap();
        assert_eq!(packaged_cli(&gui), Some(installed));

        let app = path.join("DocRedock.app/Contents/MacOS");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir(path.join("DocRedock.Cli")).unwrap();
        assert!(packaged_cli(&app.join("DocRedock")).is_none());
        fs::remove_dir(path.join("DocRedock.Cli")).unwrap();
        let cli = path.join("DocRedock.Cli");
        fs::write(&cli, []).unwrap();
        assert_eq!(packaged_cli(&app.join("DocRedock")), Some(cli));
    }
}
