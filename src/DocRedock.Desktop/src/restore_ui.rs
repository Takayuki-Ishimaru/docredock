use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

use docredock_rust::{
    Error as RestoreError,
    cancellation::{Token, was_cancelled},
    restore::{self, RestoreResult},
};
use eframe::egui::{self, RichText};

use crate::{ERROR, MUTED, SUCCESS, card, workflow::has_extension};

#[derive(Default)]
pub(crate) struct RestorePanel {
    markdown: Option<PathBuf>,
    destination: Option<PathBuf>,
    worker: Option<RestoreWorker>,
    outcome: Option<Outcome>,
    error: Option<String>,
    cancelled: bool,
    allow_pdf_redraw: bool,
}

struct RestoreWorker {
    receiver: Receiver<Result<Outcome, RestoreError>>,
    cancellation: Token,
}

enum Outcome {
    Checked(u64),
    Restored(RestoreResult),
}

impl RestorePanel {
    pub(crate) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    pub(crate) fn select(&mut self, paths: Vec<PathBuf>) {
        if self.busy() || paths.is_empty() {
            return;
        }
        self.destination = None;
        self.outcome = None;
        self.cancelled = false;
        self.allow_pdf_redraw = false;
        if let [path] = paths.as_slice()
            && has_extension(path, "md")
            && path.is_file()
        {
            self.markdown = Some(path.clone());
            self.error = None;
        } else {
            self.markdown = None;
            self.error = Some("復元用Markdownを1件選んでください。".into());
        }
    }

    pub(crate) fn poll(&mut self) {
        let Some(worker) = &self.worker else { return };
        match worker.receiver.try_recv() {
            Ok(Ok(outcome)) => self.outcome = Some(outcome),
            Ok(Err(error)) if was_cancelled(&error) => self.cancelled = true,
            Ok(Err(error)) => self.error = Some(format!("復元に失敗しました。{error}")),
            Err(TryRecvError::Disconnected) => {
                self.error = Some("復元処理が途中で終了しました。".into())
            }
            Err(TryRecvError::Empty) => return,
        }
        self.worker = None;
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        card(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading("文書を復元");
            ui.add_enabled_ui(!self.busy(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Markdownを選択…").clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .set_parent(frame)
                            .add_filter("復元用Markdown", &["md"])
                            .pick_file()
                    {
                        self.select(vec![path]);
                    }
                    ui.label(self.markdown.as_deref().map_or_else(
                        || "Markdownをここにドロップできます。".into(),
                        |path| path.display().to_string(),
                    ));
                });
                ui.label(
                    RichText::new("対応する .drmd をMarkdownと一緒に置いてください。").color(MUTED),
                );
                ui.add_enabled_ui(self.markdown.is_some(), |ui| {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("復元先ファイルを指定…").clicked() {
                            let mut dialog = rfd::FileDialog::new().set_parent(frame);
                            if let Some(parent) = self.markdown.as_deref().and_then(Path::parent) {
                                dialog = dialog.set_directory(parent);
                            }
                            if let Some(path) = dialog.save_file() {
                                self.destination = Some(path);
                                self.outcome = None;
                                self.error = None;
                                self.cancelled = false;
                            }
                        }
                        if self.destination.is_some() && ui.small_button("既定に戻す").clicked()
                        {
                            self.destination = None;
                            self.outcome = None;
                            self.error = None;
                            self.cancelled = false;
                        }
                    });
                    ui.label(self.destination.as_deref().map_or_else(
                        || "Markdownと同じ場所に復元します。".into(),
                        |path| path.display().to_string(),
                    ));
                    if ui.checkbox(&mut self.allow_pdf_redraw, "編集済みPDFの再描画を許可")
                        .on_hover_text("F3でPDFの本文編集を反映します。ページ配置や図表が変わる場合があります。")
                        .changed()
                    {
                        self.outcome = None;
                        self.error = None;
                        self.cancelled = false;
                    }
                });
            });
            if let Some(error) = &self.error {
                ui.label(RichText::new(error).color(ERROR));
            }
            if self.cancelled {
                ui.label(RichText::new("復元をキャンセルしました。").color(MUTED));
            }
            match &self.outcome {
                Some(Outcome::Checked(bytes)) => {
                    ui.label(
                        RichText::new(format!("試験復元が完了しました（{bytes} バイト）。"))
                            .color(SUCCESS),
                    );
                }
                Some(Outcome::Restored(result)) => {
                    ui.label(
                        RichText::new(format!(
                            "復元済み  {}  {}",
                            result.fidelity,
                            result.output_path.display()
                        ))
                        .color(SUCCESS),
                    );
                }
                None => {}
            }
        });
    }

    pub(crate) fn actions(&mut self, ui: &mut egui::Ui) {
        if let Some(worker) = &self.worker {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("復元ファイルを検証中…");
                crate::cancel_button(ui, &worker.cancellation);
            });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(self.markdown.is_some(), |ui| {
                if ui.button("試験復元").clicked() {
                    self.start(ui.ctx(), true);
                } else if ui.button("復元する").clicked() {
                    self.start(ui.ctx(), false);
                }
            });
            if let Some(Outcome::Restored(result)) = &self.outcome
                && ui.button("復元先を開く").clicked()
                && let Some(parent) = result.output_path.parent()
                && let Err(error) = open::that_detached(parent)
            {
                self.error = Some(format!("復元先を開けませんでした。{error}"));
            }
        });
    }

    fn start(&mut self, context: &egui::Context, verify_only: bool) {
        if self.busy() {
            return;
        }
        let Some(markdown) = self.markdown.clone() else {
            return;
        };
        let destination = self.destination.clone();
        let allow_pdf_redraw = self.allow_pdf_redraw;
        let context = context.clone();
        let (sender, receiver) = mpsc::channel();
        let cancellation = Token::default();
        let worker_cancellation = cancellation.clone();
        self.error = None;
        self.outcome = None;
        self.cancelled = false;
        match std::thread::Builder::new()
            .name("docredock-restore".into())
            .spawn(move || {
                let result = worker_cancellation.run(|| match (verify_only, allow_pdf_redraw) {
                    (true, false) => restore::preflight(&markdown).map(Outcome::Checked),
                    (true, true) => {
                        restore::preflight_with_render_fallback(&markdown).map(Outcome::Checked)
                    }
                    (false, false) => {
                        restore::restore_auto(&markdown, destination.as_deref(), false)
                            .map(Outcome::Restored)
                    }
                    (false, true) => restore::restore_with_render_fallback(
                        &markdown,
                        destination.as_deref(),
                        false,
                    )
                    .map(Outcome::Restored),
                });
                let _ = sender.send(result);
                context.request_repaint();
            }) {
            Ok(_) => {
                self.worker = Some(RestoreWorker {
                    receiver,
                    cancellation,
                })
            }
            Err(error) => self.error = Some(format!("復元を開始できませんでした。{error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use docredock_rust::roundtrip_export::{Profile, SidecarForm, export_roundtrip};
    use std::time::{Duration, Instant};

    fn finish(panel: &mut RestorePanel) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while panel.busy() && Instant::now() < deadline {
            panel.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!panel.busy());
    }

    #[test]
    fn invalid_drop_clears_the_previous_restore_selection() {
        let temp = tempfile::tempdir().unwrap();
        let markdown = temp.path().join("selected.md");
        std::fs::write(&markdown, "# Selected").unwrap();
        let mut panel = RestorePanel::default();
        panel.select(vec![markdown.clone()]);
        assert_eq!(panel.markdown.as_ref(), Some(&markdown));
        panel.destination = Some(temp.path().join("restored.docx"));
        panel.outcome = Some(Outcome::Checked(42));
        panel.allow_pdf_redraw = true;

        panel.select(vec![temp.path().join("invalid.xlsx")]);

        assert!(panel.markdown.is_none());
        assert!(panel.destination.is_none());
        assert!(panel.outcome.is_none());
        assert!(panel.error.is_some());
        assert!(!panel.allow_pdf_redraw);
        panel.start(&egui::Context::default(), false);
        assert!(!panel.busy());
    }

    #[test]
    fn cancelled_restore_returns_to_the_selected_workflow_without_an_error() {
        let cancellation = Token::default();
        let (sender, receiver) = mpsc::channel();
        let mut panel = RestorePanel {
            markdown: Some(PathBuf::from("selected.md")),
            worker: Some(RestoreWorker {
                receiver,
                cancellation: cancellation.clone(),
            }),
            ..Default::default()
        };
        cancellation.cancel();
        sender
            .send(cancellation.run(|| panic!("cancelled restore must not start")))
            .unwrap();
        panel.poll();
        assert!(panel.cancelled);
        assert!(!panel.busy());
        assert!(panel.markdown.is_some());
        assert!(panel.error.is_none());
        assert!(panel.outcome.is_none());
    }

    #[test]
    fn restore_workflow_checks_then_restores_a_roundtrip_output() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/image_nospace.docx");
        let export = export_roundtrip(
            &source,
            temp.path(),
            false,
            false,
            Profile::RoundTrip,
            SidecarForm::Zip,
        )
        .unwrap();
        let destination = temp.path().join("復元.docx");
        let mut panel = RestorePanel::default();
        panel.select(vec![export.output_path]);
        panel.destination = Some(destination.clone());
        let context = egui::Context::default();
        panel.start(&context, true);
        finish(&mut panel);
        assert!(
            matches!(panel.outcome, Some(Outcome::Checked(_))),
            "{:?}",
            panel.error
        );
        assert!(!destination.exists());
        panel.start(&context, false);
        finish(&mut panel);
        assert!(
            matches!(&panel.outcome, Some(Outcome::Restored(result)) if result.fidelity == "F0"),
            "{:?}",
            panel.error
        );
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            std::fs::read(source).unwrap()
        );
        panel.start(&context, false);
        finish(&mut panel);
        assert!(panel.error.is_some());
    }

    #[test]
    fn edited_pdf_requires_opt_in_and_preflight_leaves_the_destination_empty() {
        use docredock_rust::markdown_render::{Format, Options, render_file};
        use docredock_rust::roundtrip_export::export_roundtrip_to;

        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("original.md");
        std::fs::write(&source, "The original PDF body.\n").unwrap();
        let pdf = render_file(&source, None, Format::Pdf, false, &Options::default())
            .unwrap()
            .output_path;
        let original = std::fs::read(&pdf).unwrap();
        let projection = directory.path().join("edited.md");
        export_roundtrip_to(
            &pdf,
            &projection,
            true,
            false,
            Profile::RoundTrip,
            SidecarForm::Zip,
        )
        .unwrap();
        let edited = std::fs::read_to_string(&projection)
            .unwrap()
            .replace("The original PDF body.", "The edited PDF body.");
        std::fs::write(&projection, edited).unwrap();

        let mut panel = RestorePanel::default();
        panel.select(vec![projection]);
        let destination = directory.path().join("restored.pdf");
        panel.destination = Some(destination.clone());
        let context = egui::Context::default();
        panel.start(&context, false);
        finish(&mut panel);
        assert!(panel.error.is_some());
        assert!(!destination.exists());

        panel.allow_pdf_redraw = true;
        panel.start(&context, true);
        finish(&mut panel);
        assert!(
            matches!(panel.outcome, Some(Outcome::Checked(_))),
            "{:?}",
            panel.error
        );
        assert!(!destination.exists());
        panel.start(&context, false);
        finish(&mut panel);
        assert!(
            matches!(&panel.outcome, Some(Outcome::Restored(result)) if result.fidelity == "F3"),
            "{:?}",
            panel.error
        );
        assert!(destination.is_file());
        assert_eq!(std::fs::read(pdf).unwrap(), original);
    }
}
