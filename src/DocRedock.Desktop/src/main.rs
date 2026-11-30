#![cfg_attr(
    all(windows, not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

mod agent_setup;
mod export;
mod package_review;
mod restore_ui;
mod review;
mod review_data;
mod sheet_picker;
mod startup;
mod update;
mod workflow;

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use docredock_rust::{
    ContentPolicy, Error as ConversionError,
    ai_package::{self, PackageSize},
    cancellation::{Token, was_cancelled},
    export_inputs,
    html::Layout,
    roundtrip_export::SidecarForm,
    visual_inference::VisualInferenceMode,
    word_revisions::RevisionMode,
};
use eframe::egui::{self, Color32, RichText};
use export::{Completed, Kind, Options};
use restore_ui::RestorePanel;
use sheet_picker::SheetPicker;
use workflow::{EXTENSIONS, Source, add_sources, file_name, has_extension};

const INK: Color32 = Color32::from_rgb(25, 24, 39);
const MUTED: Color32 = Color32::from_rgb(85, 83, 107);
const EDGE: Color32 = Color32::from_rgb(227, 222, 233);
const CANVAS: Color32 = Color32::from_rgb(247, 245, 250);
const LAVENDER: Color32 = Color32::from_rgb(198, 167, 232);
const BLUE: Color32 = Color32::from_rgb(64, 87, 214);
const ORANGE: Color32 = Color32::from_rgb(255, 107, 26);
const SUCCESS: Color32 = Color32::from_rgb(25, 113, 66);
const ERROR: Color32 = Color32::from_rgb(161, 45, 54);

fn main() {
    let input = match startup::parse(std::env::args_os().skip(1)) {
        Ok(startup::Startup::Version) => {
            println!("DocRedock {}", docredock_rust::VERSION);
            return;
        }
        Ok(startup::Startup::Help) => {
            println!(
                "Usage: docredock-desktop-rust [--] [DOCUMENT ...]\n       docredock-desktop-rust --version"
            );
            return;
        }
        Ok(startup::Startup::Open(paths)) => paths,
        Err(message) => {
            eprintln!("DocRedock: {message}");
            std::process::exit(2);
        }
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([880.0, 680.0])
            .with_min_inner_size([650.0, 530.0])
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    if let Err(error) = eframe::run_native(
        "DocRedock",
        options,
        Box::new(move |context| {
            context.egui_ctx.set_theme(egui::Theme::Light);
            let mut visuals = egui::Visuals::light();
            visuals.override_text_color = Some(INK);
            visuals.hyperlink_color = BLUE;
            visuals.selection.bg_fill = LAVENDER;
            visuals.selection.stroke.color = INK;
            context.egui_ctx.set_visuals(visuals);
            let mut desktop = Desktop::default();
            desktop.handle_paths(input);
            desktop.update.start(&context.egui_ctx, true);
            Ok(Box::new(desktop))
        }),
    ) {
        let message = format!("画面を起動できませんでした。{error}");
        eprintln!("DocRedock: {message}");
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("DocRedock")
            .set_description(message)
            .show();
        std::process::exit(1);
    }
}

#[derive(Default)]
struct Desktop {
    mode: Mode,
    sources: Vec<Source>,
    destination: Option<PathBuf>,
    settings: Options,
    worker: Option<ExportWorker>,
    results: Vec<Result<Completed, String>>,
    notice: Option<String>,
    error: Option<String>,
    review: Option<ReviewWindow>,
    review_job: Option<ReviewJob>,
    review_error: Option<String>,
    review_open: bool,
    restore: RestorePanel,
    sheet_job: Option<Receiver<Result<SheetPicker, String>>>,
    sheet_picker: Option<SheetPicker>,
    sheet_picker_open: bool,
    update: update::Checker,
    agents: agent_setup::Panel,
}

struct ExportWorker {
    receiver: Receiver<ExportEvent>,
    cancellation: Token,
    final_index: Option<usize>,
}

struct ReviewJob {
    receiver: Receiver<Result<ReviewContent, String>>,
    cancellation: Option<Token>,
}

#[derive(Debug)]
enum ExportEvent {
    Converted(Result<Completed, String>),
    Cancelled,
}

#[derive(Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Export,
    Restore,
}

enum ReviewWindow {
    Comparison(review::ReviewWindow),
    Package(package_review::Report),
    Estimate(PackageSize),
}

enum ReviewContent {
    Comparison(Vec<review::ReviewPage>),
    Package(package_review::Report),
    Estimate(PackageSize),
}

impl eframe::App for Desktop {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker();
        self.poll_review();
        if let Some(ReviewWindow::Package(package)) = &mut self.review {
            package.poll();
        }
        self.poll_sheets();
        self.restore.poll();
        self.update.poll(ctx);
        self.agents.poll(ctx);
        if self.busy() {
            // A disconnected worker may have terminated before its next repaint.
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let drops = ui
            .ctx()
            .input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        if self.interactive() && !drops.is_empty() {
            self.handle_paths(
                drops
                    .into_iter()
                    .map(|file| file.path().to_path_buf())
                    .collect(),
            );
        }
        egui::Panel::top("docredock_header")
            .resizable(false)
            .frame(bar_frame())
            .show(ui, |ui| {
                ui.heading(RichText::new("DocRedock").size(25.0).color(INK));
                self.update.show(ui);
                ui.add_enabled_ui(self.interactive(), |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.mode, Mode::Export, "書き出し");
                        ui.selectable_value(&mut self.mode, Mode::Restore, "復元");
                        if ui.button("AI連携").clicked() {
                            self.agents.open(ui.ctx());
                        }
                        ui.menu_button("パッケージを読む", |ui| {
                            let dialog = rfd::FileDialog::new().set_parent(frame);
                            let path = if ui.button("ZIPを選択…").clicked() {
                                ui.close();
                                dialog.add_filter("AIパッケージ", &["zip"]).pick_file()
                            } else if ui.button("フォルダーを選択…").clicked() {
                                ui.close();
                                dialog.pick_folder()
                            } else {
                                None
                            };
                            if let Some(path) = path {
                                self.start_package_review(ui.ctx(), path);
                            }
                        });
                    });
                });
                if let Some(message) = &self.review_error {
                    let dismiss = ui
                        .horizontal_wrapped(|ui| {
                            ui.colored_label(ERROR, message);
                            ui.small_button("閉じる").clicked()
                        })
                        .inner;
                    if dismiss {
                        self.review_error = None;
                    }
                }
                if self.mode == Mode::Restore && self.review_job.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("パッケージを確認中…");
                    });
                }
            });
        egui::Panel::bottom("docredock_actions")
            .resizable(false)
            .frame(bar_frame())
            .show(ui, |ui| match self.mode {
                Mode::Export => self.show_actions(ui),
                Mode::Restore => self.restore.actions(ui),
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(CANVAS))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::NONE
                            .inner_margin(egui::Margin::same(19))
                            .show(ui, |ui| match self.mode {
                                Mode::Export => {
                                    self.show_sources(ui, frame);
                                    ui.add_space(12.0);
                                    self.show_settings(ui, frame);
                                }
                                Mode::Restore => self.restore.show(ui, frame),
                            });
                    });
            });
        self.agents.show(ui.ctx());
        if let Some(window) = self.review.as_mut() {
            match window {
                ReviewWindow::Comparison(window) => window.show(ui, &mut self.review_open),
                ReviewWindow::Package(window) => window.show(ui, &mut self.review_open),
                ReviewWindow::Estimate(estimate) => {
                    egui::Window::new("AIパッケージの分割見積もり")
                        .open(&mut self.review_open)
                        .show(ui.ctx(), |ui| {
                            show_package_size(ui, estimate);
                            ui.label("OCR 実行前の見積もりです。");
                        });
                }
            }
            let busy = matches!(window, ReviewWindow::Package(package) if package.busy());
            if !self.review_open && !busy {
                self.review = None;
            }
        }
        if let Some(picker) = &mut self.sheet_picker {
            if let Some(selection) = picker.show(ui.ctx(), &mut self.sheet_picker_open)
                && let Some(source) = self
                    .sources
                    .iter_mut()
                    .find(|source| source.path == picker.source)
                && source.sheets != selection
            {
                source.sheets = selection;
                self.results.clear();
            }
            if !self.sheet_picker_open {
                self.sheet_picker = None;
            }
        }
    }
}

fn bar_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(Color32::WHITE)
        .stroke(egui::Stroke::new(1.0, EDGE))
        .inner_margin(egui::Margin::symmetric(21, 13))
}

fn card(highlight: bool) -> egui::Frame {
    egui::Frame::NONE
        .fill(if highlight {
            Color32::from_rgb(245, 238, 253)
        } else {
            Color32::WHITE
        })
        .stroke(egui::Stroke::new(
            1.0,
            if highlight { LAVENDER } else { EDGE },
        ))
        .corner_radius(10)
        .inner_margin(egui::Margin::same(16))
}

impl Desktop {
    fn busy(&self) -> bool {
        self.worker.is_some()
            || self.review_job.is_some()
            || matches!(&self.review, Some(ReviewWindow::Package(package)) if package.busy())
            || self.sheet_job.is_some()
            || self.restore.busy()
    }

    fn interactive(&self) -> bool {
        !self.busy() && self.sheet_picker.is_none()
    }

    fn handle_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if self.mode == Mode::Restore
            || matches!(paths.as_slice(), [path] if has_extension(path, "md"))
        {
            self.mode = Mode::Restore;
            self.restore.select(paths);
        } else {
            self.add_files(paths);
        }
    }

    fn add_files(&mut self, added: Vec<PathBuf>) {
        let before = self.sources.len();
        let imports = add_sources(&mut self.sources, added);
        if self.sources.len() != before {
            self.results.clear();
        }
        self.error = imports.rejected.first().map(|path| {
            format!(
                "対応する文書として追加できなかったファイルが{}件あります。{}",
                imports.rejected.len(),
                file_name(path)
            )
        });
        self.notice = (imports.duplicates > 0)
            .then(|| format!("追加済みの文書が{}件あります。", imports.duplicates));
    }

    fn show_sources(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ready = self.interactive();
        let hovering = ready && ui.input(|input| !input.raw.hovered_files.is_empty());
        card(hovering).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.heading("文書");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(ready, egui::Button::new("文書を追加…"))
                        .clicked()
                        && let Some(files) = rfd::FileDialog::new()
                            .set_title("変換する文書を選択")
                            .set_parent(frame)
                            .add_filter("DocRedock 対応文書", &EXTENSIONS)
                            .pick_files()
                    {
                        self.add_files(files);
                    }
                    if ui
                        .add_enabled(ready, egui::Button::new("フォルダーから追加…"))
                        .clicked()
                        && let Some(folder) = rfd::FileDialog::new().set_parent(frame).pick_folder()
                    {
                        match export_inputs::expand(&[folder], true, false) {
                            Ok(files) => self.add_files(files),
                            Err(error) => {
                                self.error =
                                    Some(format!("フォルダーを読み込めませんでした。{error}"))
                            }
                        }
                    }
                });
            });
            ui.add_space(4.0);
            if self.sources.is_empty() || hovering {
                ui.label(
                    RichText::new("DOCX・XLSX・PPTX・PDFをここにドロップできます。").color(MUTED),
                );
            }
            let mut remove = None;
            let mut review = None;
            let mut package = None;
            let mut sheets = None;
            let mut restore = None;
            let mut final_index = None;
            for (index, source) in self.sources.iter().enumerate() {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(file_name(&source.path)).strong())
                        .on_hover_text(source.path.display().to_string());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ready && ui.small_button("一覧から外す").clicked() {
                            remove = Some(index);
                        }
                        if has_extension(&source.path, "xlsx") {
                            let label = if source.sheets.is_empty() {
                                "シートを選択…".into()
                            } else {
                                format!("{} シートを選択中", source.sheets.len())
                            };
                            if ui.add_enabled(ready, egui::Button::new(label)).clicked() {
                                sheets = Some((source.path.clone(), source.sheets.clone()));
                            }
                        }
                    });
                });
                match self.results.get(index) {
                    Some(Ok(result)) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!("保存済み  {}", result.path.display()))
                                    .color(SUCCESS),
                            );
                            if result.kind.reviewable() {
                                if ui
                                    .add_enabled(ready, egui::Button::new("比較レビュー"))
                                    .clicked()
                                {
                                    review = Some((
                                        source.path.clone(),
                                        result.path.clone(),
                                        result.sheets.clone(),
                                        result.ocr_language.clone(),
                                    ));
                                }
                            } else {
                                if result.kind.is_package()
                                    && ui
                                        .add_enabled(ready, egui::Button::new("パッケージを確認"))
                                        .clicked()
                                {
                                    package = Some(result.path.clone());
                                }
                                if ui
                                    .add_enabled(
                                        ready,
                                        egui::Button::new(
                                            if result.kind == Kind::AiPackageDirectory {
                                                "フォルダーを開く"
                                            } else {
                                                "ファイルを開く"
                                            },
                                        ),
                                    )
                                    .clicked()
                                    && let Err(error) = open::that_detached(&result.path)
                                {
                                    self.error = Some(format!(
                                        "保存したファイルを開けませんでした。{error}"
                                    ));
                                }
                            }
                        });
                        if let Some(sidecar) = &result.sidecar {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(sidecar.display().to_string());
                                if ui
                                    .add_enabled(ready, egui::Button::new("復元画面へ"))
                                    .clicked()
                                {
                                    restore = Some(result.path.clone());
                                }
                            });
                        }
                        if let Some(review) = &result.revision_review {
                            ui.horizontal_wrapped(|ui| {
                                let warning = if review.includes_deleted_text {
                                    "削除された内容を含む変更履歴があります。共有前に確認してください。"
                                } else {
                                    "変更履歴があります。共有前に確認してください。"
                                };
                                ui.label(RichText::new(warning).color(ORANGE));
                                if ui.add_enabled(ready, egui::Button::new("最終版で書き出し直す")).clicked() {
                                    final_index = Some(index);
                                }
                            });
                        }
                        if let Some(size) = &result.package_size {
                            show_package_size(ui, size);
                        }
                        for warning in &result.warnings {
                            ui.label(RichText::new(warning).color(MUTED));
                        }
                    }
                    Some(Err(message)) => {
                        ui.label(RichText::new(message).color(ERROR));
                    }
                    None if index == self.results.len() => {
                        if let Some(worker) = &self.worker {
                            let label = if worker.cancellation.is_cancelled() {
                                "キャンセル中…"
                            } else {
                                "変換中…"
                            };
                            ui.label(RichText::new(label).color(BLUE));
                        }
                    }
                    None => {}
                }
            }
            if let Some(index) = remove {
                self.sources.remove(index);
                self.results.clear();
                self.error = None;
                self.notice = None;
            }
            if let Some((source, output, sheets, language)) = review {
                self.start_review(ui.ctx(), source, output, sheets, language);
            }
            if let Some(path) = package {
                self.start_package_review(ui.ctx(), path);
            }
            if let Some((source, selection)) = sheets {
                self.start_sheet_selection(ui.ctx(), source, selection);
            }
            if let Some(markdown) = restore {
                self.mode = Mode::Restore;
                self.restore.select(vec![markdown]);
            }
            if let Some(index) = final_index {
                self.start_final_export(ui.ctx(), index);
            }
        });
    }

    fn show_settings(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        card(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading("書き出し設定");
            ui.add_space(4.0);
            ui.add_enabled_ui(self.interactive(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("形式");
                    egui::ComboBox::from_id_salt("export-kind")
                        .selected_text(self.settings.kind.label())
                        .show_ui(ui, |ui| {
                            for kind in Kind::ALL {
                                ui.selectable_value(&mut self.settings.kind, kind, kind.label());
                            }
                        });
                });
                match self.settings.kind {
                    Kind::Html => {
                        const LAYOUTS: [(Layout, &str); 3] = [
                            (Layout::Auto, "自動"),
                            (Layout::Source, "原本レイアウト"),
                            (Layout::Structured, "見出し・表"),
                        ];
                        let label = LAYOUTS
                            .iter()
                            .find(|(layout, _)| *layout == self.settings.html_layout)
                            .map_or("自動", |(_, label)| label);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("HTMLの構成");
                            egui::ComboBox::from_id_salt("html-layout")
                                .selected_text(label)
                                .show_ui(ui, |ui| {
                                    for (layout, label) in LAYOUTS {
                                        ui.selectable_value(
                                            &mut self.settings.html_layout,
                                            layout,
                                            label,
                                        );
                                    }
                                });
                        });
                    }
                    Kind::AiPackage | Kind::AiPackageDirectory => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("分割の目安（文字数）");
                            ui.add(
                                egui::DragValue::new(&mut self.settings.package_chars)
                                    .range(128..=1_000_000)
                                    .speed(20),
                            );
                        });
                        ui.checkbox(
                            &mut self.settings.package_row_blocks,
                            "大きなExcelの表を行ごとに分割",
                        );
                        let label = if self.sources.len() > 1 {
                            "先頭の文書の分割数を見積もる"
                        } else {
                            "分割数を見積もる"
                        };
                        if ui
                            .add_enabled(!self.sources.is_empty(), egui::Button::new(label))
                            .clicked()
                        {
                            self.start_package_estimate(ui.ctx());
                        }
                    }
                    Kind::RoundTrip | Kind::Audit => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("サイドカー形式");
                            ui.selectable_value(
                                &mut self.settings.sidecar,
                                SidecarForm::Directory,
                                "フォルダー",
                            );
                            ui.selectable_value(
                                &mut self.settings.sidecar,
                                SidecarForm::Zip,
                                "ZIP",
                            );
                        });
                        ui.label(RichText::new("復元用 .drmd には原本が含まれます。").color(MUTED));
                    }
                    Kind::Markdown => {}
                }
                if self.settings.kind.profile().is_none() {
                    self.show_content_policy(ui);
                    self.show_visual_inference(ui);
                }
                ui.horizontal(|ui| {
                    if ui.button("出力フォルダーを選択…").clicked() {
                        let mut dialog = rfd::FileDialog::new()
                            .set_title("出力フォルダーを選択")
                            .set_parent(frame);
                        if let Some(directory) = &self.destination {
                            dialog = dialog.set_directory(directory);
                        }
                        if let Some(directory) = dialog.pick_folder() {
                            self.destination = Some(directory);
                            self.error = None;
                        }
                    }
                    if self.destination.is_some() && ui.small_button("既定に戻す").clicked() {
                        self.destination = None;
                        self.error = None;
                    }
                    let folder = self.destination.as_ref().map_or_else(
                        || "元の文書と同じフォルダー".to_owned(),
                        |directory| directory.display().to_string(),
                    );
                    ui.label(RichText::new(folder).color(MUTED));
                });
                if ui
                    .checkbox(&mut self.settings.allow_pdf, "PDFを含める")
                    .changed()
                {
                    self.error = None;
                }
                if self.settings.kind == Kind::Markdown {
                    ui.add_enabled_ui(
                        self.settings.allow_pdf
                            && self.settings.content_policy != ContentPolicy::Sanitized,
                        |ui| {
                            ui.checkbox(&mut self.settings.ocr_pdf, "PDFをOCRで読み取る");
                            if self.settings.ocr_pdf {
                                ui.horizontal(|ui| {
                                    ui.label("OCR言語");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.settings.ocr_language)
                                            .hint_text("eng または jpn+eng")
                                            .desired_width(130.0),
                                    );
                                });
                            }
                        },
                    );
                }
                ui.checkbox(
                    &mut self.settings.keep_extension,
                    "出力名に元の拡張子を残す",
                );
                ui.add_enabled(
                    self.settings.kind != Kind::AiPackageDirectory,
                    egui::Checkbox::new(
                        &mut self.settings.overwrite,
                        "既存の書き出し結果を上書きする",
                    ),
                );
            });
        });
    }

    fn show_content_policy(&mut self, ui: &mut egui::Ui) {
        const POLICIES: [(ContentPolicy, &str); 3] = [
            (ContentPolicy::Visible, "表示される内容"),
            (ContentPolicy::Complete, "非表示内容も含める"),
            (ContentPolicy::Sanitized, "プライバシー優先"),
        ];
        const REVISIONS: [(Option<RevisionMode>, &str); 4] = [
            (None, "共有範囲に合わせる"),
            (Some(RevisionMode::Final), "最終版のみ"),
            (Some(RevisionMode::Markup), "履歴付き"),
            (Some(RevisionMode::Reject), "変更履歴がある文書を拒否"),
        ];
        let previous = self.settings.content_policy;
        ui.horizontal_wrapped(|ui| {
            ui.label("共有範囲");
            let label = POLICIES
                .iter()
                .find(|(policy, _)| *policy == previous)
                .unwrap()
                .1;
            egui::ComboBox::from_id_salt("content-policy")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for (policy, label) in POLICIES {
                        ui.selectable_value(&mut self.settings.content_policy, policy, label);
                    }
                });
        });
        if self.settings.content_policy != previous {
            self.settings.allow_revision_sharing = false;
        }

        if self
            .sources
            .iter()
            .any(|source| has_extension(&source.path, "docx"))
        {
            let previous = self.settings.word_revisions;
            ui.horizontal_wrapped(|ui| {
                ui.label("Wordの変更履歴");
                let label = REVISIONS
                    .iter()
                    .find(|(mode, _)| *mode == previous)
                    .unwrap()
                    .1;
                egui::ComboBox::from_id_salt("word-revisions")
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        for (mode, label) in REVISIONS {
                            ui.selectable_value(&mut self.settings.word_revisions, mode, label);
                        }
                    });
            });
            if self.settings.word_revisions != previous {
                self.settings.allow_revision_sharing = false;
            }
            if self.settings.content_policy == ContentPolicy::Sanitized
                && self.settings.word_revisions == Some(RevisionMode::Markup)
            {
                ui.checkbox(
                    &mut self.settings.allow_revision_sharing,
                    "削除内容も含め、変更履歴の共有を許可する",
                );
            }
        }
    }

    fn show_visual_inference(&mut self, ui: &mut egui::Ui) {
        const MODES: [(VisualInferenceMode, &str); 3] = [
            (VisualInferenceMode::NativeOnly, "文書に記録された図表のみ"),
            (VisualInferenceMode::Safe, "根拠が明確な接続を復元"),
            (VisualInferenceMode::Balanced, "配置からの推定も含める"),
        ];
        ui.horizontal_wrapped(|ui| {
            ui.label("図表推論");
            let label = MODES
                .iter()
                .find(|(mode, _)| *mode == self.settings.visual_inference)
                .unwrap()
                .1;
            egui::ComboBox::from_id_salt("visual-inference")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for (mode, label) in MODES {
                        ui.selectable_value(&mut self.settings.visual_inference, mode, label);
                    }
                });
        });
    }

    fn show_actions(&mut self, ui: &mut egui::Ui) {
        if self.review_job.is_some() || self.sheet_job.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                let cancellation = self
                    .review_job
                    .as_ref()
                    .and_then(|job| job.cancellation.as_ref());
                ui.label(if cancellation.is_some() {
                    "分割数を見積もり中…"
                } else if self.review_job.is_some() {
                    "レビューを読み込み中…"
                } else {
                    "シート一覧を読み込み中…"
                });
                if let Some(token) = cancellation {
                    cancel_button(ui, token);
                }
            });
        }
        if let Some(message) = &self.notice {
            ui.label(RichText::new(message).color(MUTED));
        }
        if let Some(message) = &self.error {
            ui.label(RichText::new(message).color(ERROR));
        }
        if let Some(worker) = &self.worker {
            if worker.final_index.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("最終版を書き出し中…");
                });
            } else {
                ui.add(
                    egui::ProgressBar::new(self.results.len() as f32 / self.sources.len() as f32)
                        .fill(BLUE)
                        .text(format!(
                            "{} / {} 件",
                            self.results.len(),
                            self.sources.len()
                        )),
                );
            }
            cancel_button(ui, &worker.cancellation);
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let can_export = !self.sources.is_empty() && self.interactive();
            let label = RichText::new("書き出す").strong();
            let button = if can_export {
                egui::Button::new(label.color(INK)).fill(ORANGE)
            } else {
                egui::Button::new(label)
            };
            if ui.add_enabled(can_export, button).clicked() {
                self.start_export(ui.ctx());
            }

            let successful = self.results.iter().filter(|result| result.is_ok()).count();
            if !self.results.is_empty() {
                ui.label(format!(
                    "保存済み {}件  ·  失敗 {}件",
                    successful,
                    self.results.len() - successful
                ));
            } else if self.sources.is_empty() {
                ui.label(RichText::new("文書を追加してください。").color(MUTED));
            }
            if let Some(folder) = self
                .results
                .iter()
                .find_map(|result| result.as_ref().ok().and_then(|result| result.path.parent()))
                && ui.button("保存先を開く").clicked()
                && let Err(error) = open::that_detached(folder)
            {
                self.error = Some(format!("保存先を開けませんでした。{error}"));
            }
        });
    }

    fn start_export(&mut self, context: &egui::Context) {
        if !self.interactive() {
            return;
        }
        self.notice = None;
        let jobs = match self
            .settings
            .plan(&self.sources, self.destination.as_deref())
        {
            Ok(jobs) => jobs,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        self.launch_export(context, jobs, self.settings.clone(), None);
    }

    fn start_final_export(&mut self, context: &egui::Context, index: usize) {
        if !self.interactive() {
            return;
        }
        let Some((source, Ok(result))) = self.sources.get(index).zip(self.results.get(index))
        else {
            return;
        };
        match result.plan_final(&source.path) {
            Ok((settings, job)) => self.launch_export(context, vec![job], settings, Some(index)),
            Err(error) => self.error = Some(error),
        }
    }

    fn launch_export(
        &mut self,
        context: &egui::Context,
        jobs: Vec<export::Job>,
        settings: Options,
        final_index: Option<usize>,
    ) {
        let (sender, receiver) = mpsc::channel();
        let cancellation = Token::default();
        let worker_cancellation = cancellation.clone();
        let context = context.clone();
        let worker = std::thread::Builder::new()
            .name("docredock-export".into())
            .spawn(move || {
                run_export_jobs(jobs, &worker_cancellation, sender, &context, |job| {
                    settings.convert(job)
                })
            });
        match worker {
            Ok(_) => {
                self.error = None;
                self.notice = None;
                if final_index.is_none() {
                    self.results.clear();
                }
                self.worker = Some(ExportWorker {
                    receiver,
                    cancellation,
                    final_index,
                });
            }
            Err(error) => {
                self.error = Some(format!("変換処理を開始できませんでした。{error}"));
            }
        }
    }

    fn poll_worker(&mut self) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        if let Some(index) = worker.final_index {
            match worker.receiver.try_recv() {
                Ok(ExportEvent::Converted(Ok(result))) => {
                    if let Some(original) = self.results.get_mut(index) {
                        *original = Ok(result);
                    }
                    self.notice = Some("最終版を別の出力として保存しました。".into());
                }
                Ok(ExportEvent::Converted(Err(error))) => self.error = Some(error),
                Ok(ExportEvent::Cancelled) => {
                    self.notice = Some("最終版の書き出しをキャンセルしました。".into())
                }
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("最終版の書き出しが途中で終了しました。".into())
                }
                Err(TryRecvError::Empty) => return,
            }
            self.worker = None;
            return;
        }
        let disconnected = loop {
            match worker.receiver.try_recv() {
                Ok(ExportEvent::Converted(result)) => self.results.push(result),
                Ok(ExportEvent::Cancelled) => {
                    self.notice =
                        Some("書き出しをキャンセルしました。完了した出力は保存済みです。".into());
                    self.worker = None;
                    return;
                }
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        if self.results.len() == self.sources.len() || disconnected {
            self.worker = None;
        }
        if disconnected && self.results.len() != self.sources.len() {
            self.error = Some("変換処理が途中で終了しました。".into());
        }
    }

    fn start_review(
        &mut self,
        context: &egui::Context,
        source: PathBuf,
        markdown: PathBuf,
        sheets: Vec<String>,
        language: Option<String>,
    ) {
        self.load_review(context, None, move || {
            review_data::load(
                &source,
                &markdown,
                has_extension(&source, "pdf"),
                language.as_deref(),
                &sheets,
            )
            .map(ReviewContent::Comparison)
        });
    }

    fn start_package_review(&mut self, context: &egui::Context, path: PathBuf) {
        self.load_review(context, None, move || {
            package_review::Report::load(&path).map(ReviewContent::Package)
        });
    }

    fn start_package_estimate(&mut self, context: &egui::Context) {
        let Some(source) = self.sources.first() else {
            return;
        };
        let path = source.path.clone();
        let sheets = source.sheets.clone();
        let options = self.settings.clone();
        let cancellation = Token::default();
        let worker_token = cancellation.clone();
        self.load_review(context, Some(cancellation), move || {
            worker_token
                .run(|| {
                    ai_package::preview_with_read_options(
                        &path,
                        options.allow_pdf,
                        options.package_options(&sheets),
                        options.read_options(),
                    )
                })
                .map(ReviewContent::Estimate)
                .map_err(|error| error.to_string())
        });
    }

    fn load_review(
        &mut self,
        context: &egui::Context,
        cancellation: Option<Token>,
        load: impl FnOnce() -> Result<ReviewContent, String> + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let context = context.clone();
        self.review = None;
        self.review_open = false;
        self.review_error = None;
        let worker = std::thread::Builder::new()
            .name("docredock-review".into())
            .spawn(move || {
                let _ = sender.send(load());
                context.request_repaint();
            });
        match worker {
            Ok(_) => {
                self.review_job = Some(ReviewJob {
                    receiver,
                    cancellation,
                })
            }
            Err(error) => {
                self.review_error = Some(format!("レビューを開始できませんでした。{error}"))
            }
        }
    }

    fn poll_review(&mut self) {
        let Some(job) = self.review_job.as_ref() else {
            return;
        };
        let result = job.receiver.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        if job.cancellation.as_ref().is_some_and(Token::is_cancelled) {
            self.review_job = None;
            return;
        }
        match result {
            Ok(Ok(result)) => {
                self.review = Some(match result {
                    ReviewContent::Comparison(pages) => {
                        ReviewWindow::Comparison(review::ReviewWindow::new(pages))
                    }
                    ReviewContent::Package(report) => ReviewWindow::Package(report),
                    ReviewContent::Estimate(estimate) => ReviewWindow::Estimate(estimate),
                });
                self.review_open = true;
            }
            Ok(Err(error)) => {
                self.review_error = Some(format!("レビューを開けませんでした。{error}"))
            }
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.review_error = Some("レビュー処理が途中で終了しました。".into())
            }
        }
        self.review_job = None;
    }

    fn start_sheet_selection(
        &mut self,
        context: &egui::Context,
        source: PathBuf,
        selection: Vec<String>,
    ) {
        let (sender, receiver) = mpsc::channel();
        let context = context.clone();
        self.error = None;
        match std::thread::Builder::new()
            .name("docredock-sheets".into())
            .spawn(move || {
                let _ = sender.send(SheetPicker::load(source, &selection));
                context.request_repaint();
            }) {
            Ok(_) => self.sheet_job = Some(receiver),
            Err(error) => {
                self.error = Some(format!("シートの読み込みを開始できませんでした。{error}"))
            }
        }
    }

    fn poll_sheets(&mut self) {
        let Some(receiver) = self.sheet_job.as_ref() else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(picker)) => {
                self.sheet_picker = Some(picker);
                self.sheet_picker_open = true;
            }
            Ok(Err(error)) => self.error = Some(error),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.error = Some("シート一覧の読み込みが途中で終了しました。".into())
            }
        }
        self.sheet_job = None;
    }
}

fn show_package_size(ui: &mut egui::Ui, size: &PackageSize) {
    ui.label(format!(
        "{} 分割、目安 {} 文字、目安を超える分割 {} 件",
        size.part_count, size.target_characters, size.exceeding_parts,
    ));
    ui.label(format!(
        "全文 {} 文字、分割本文の合計 {} 文字、最大 {} 文字",
        size.document_characters, size.total_part_characters, size.maximum_part_characters,
    ));
}

fn cancel_button(ui: &mut egui::Ui, token: &Token) {
    let cancelled = token.is_cancelled();
    let label = if cancelled {
        "キャンセル中…"
    } else {
        "キャンセル"
    };
    if ui
        .add_enabled(!cancelled, egui::Button::new(label))
        .clicked()
    {
        token.cancel();
    }
}

fn run_export_jobs(
    jobs: Vec<export::Job>,
    cancellation: &Token,
    sender: Sender<ExportEvent>,
    context: &egui::Context,
    mut convert: impl FnMut(export::Job) -> Result<Completed, ConversionError>,
) {
    for job in jobs {
        let event = match cancellation.run(|| convert(job)) {
            Err(error) if was_cancelled(&error) => ExportEvent::Cancelled,
            result => ExportEvent::Converted(
                result.map_err(|error| format!("書き出しに失敗しました。{error}")),
            ),
        };
        let stop = matches!(event, ExportEvent::Cancelled);
        if sender.send(event).is_err() {
            return;
        }
        context.request_repaint();
        if stop {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn queued_sources() -> (tempfile::TempDir, Desktop) {
        let directory = tempfile::tempdir().unwrap();
        let files = ["最初の文書.docx", "次の文書.pptx"].map(|name| {
            let path = directory.path().join(name);
            std::fs::write(&path, []).unwrap();
            path
        });
        let mut desktop = Desktop::default();
        desktop.add_files(files.to_vec());
        assert_eq!(desktop.sources.len(), 2);
        (directory, desktop)
    }

    #[test]
    fn successful_and_failed_results_stay_in_queue_order() {
        let (_directory, mut desktop) = queued_sources();
        let (sender, receiver) = mpsc::channel();
        desktop.worker = Some(ExportWorker {
            receiver,
            cancellation: Token::default(),
            final_index: None,
        });
        sender
            .send(ExportEvent::Converted(Ok(Completed {
                path: PathBuf::from("最初の文書.md"),
                kind: Kind::Markdown,
                sidecar: None,
                package_size: None,
                warnings: Vec::new(),
                sheets: Vec::new(),
                ocr_language: None,
                revision_review: None,
            })))
            .unwrap();
        desktop.poll_worker();
        assert!(desktop.worker.is_some());
        assert_eq!(
            desktop.results[0].as_ref().unwrap().path,
            Path::new("最初の文書.md")
        );
        sender
            .send(ExportEvent::Converted(Err("変換エラー".into())))
            .unwrap();
        desktop.poll_worker();
        assert!(desktop.worker.is_none());
        assert_eq!(desktop.results[1], Err("変換エラー".into()));
        assert!(desktop.error.is_none());
    }

    #[test]
    fn disconnected_worker_unblocks_the_queue_and_reports_failure() {
        let (_directory, mut desktop) = queued_sources();
        let (sender, receiver) = mpsc::channel();
        desktop.worker = Some(ExportWorker {
            receiver,
            cancellation: Token::default(),
            final_index: None,
        });
        drop(sender);
        desktop.poll_worker();
        assert!(desktop.worker.is_none());
        assert!(desktop.error.is_some());
        assert!(desktop.results.is_empty());
        assert_eq!(desktop.sources.len(), 2);
    }

    #[test]
    fn cancellation_keeps_committed_output_and_stops_the_queued_conversion() {
        let (directory, mut desktop) = queued_sources();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/image_nospace.docx");
        // Both jobs load real Word fixtures, but the queued one has a separate destination.
        let next = directory.path().join("次の文書.docx");
        std::fs::copy(&fixture, &desktop.sources[0].path).unwrap();
        std::fs::copy(&fixture, &next).unwrap();
        desktop.sources.truncate(1);
        desktop.add_files(vec![next]);
        let jobs = desktop.settings.plan(&desktop.sources, None).unwrap();
        let settings = desktop.settings.clone();
        let cancellation = Token::default();
        let (sender, receiver) = mpsc::channel();
        desktop.worker = Some(ExportWorker {
            receiver,
            cancellation: cancellation.clone(),
            final_index: None,
        });
        run_export_jobs(
            jobs,
            &cancellation,
            sender,
            &egui::Context::default(),
            |job| {
                let completed = settings.convert(job)?;
                cancellation.cancel();
                Ok(completed)
            },
        );
        desktop.poll_worker();
        assert!(desktop.worker.is_none());
        assert!(desktop.error.is_none());
        assert!(desktop.notice.as_deref().unwrap().contains("キャンセル"));
        assert_eq!(desktop.results.len(), 1);
        assert!(desktop.results[0].as_ref().unwrap().path.is_file());
        assert!(!directory.path().join("次の文書.md").exists());
    }

    #[test]
    fn export_queue_writes_markdown_with_the_native_converter() {
        let directory = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/image_nospace.docx");
        let input = directory.path().join("報告書.docx");
        std::fs::copy(fixture, &input).unwrap();
        let mut desktop = Desktop {
            destination: Some(directory.path().join("export")),
            ..Default::default()
        };
        desktop.add_files(vec![input]);
        desktop.start_export(&egui::Context::default());
        let timeout = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while desktop.worker.is_some() && std::time::Instant::now() < timeout {
            desktop.poll_worker();
            if desktop.worker.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(desktop.worker.is_none());
        assert!(desktop.error.is_none(), "{:?}", desktop.error);
        assert_eq!(desktop.results.len(), 1);
        let output = desktop.results[0].as_ref().unwrap();
        assert_eq!(output.path, directory.path().join("export/報告書.md"));
        assert!(
            std::fs::read_to_string(&output.path)
                .unwrap()
                .contains("Editable OLD")
        );
    }

    #[test]
    fn reexport_final_keeps_the_revision_output_and_occupied_names() {
        let directory = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/V033Review/spec.docx");
        let input = directory.path().join("原稿.docx");
        std::fs::copy(fixture, &input).unwrap();
        let mut desktop = Desktop::default();
        desktop.settings.overwrite = true;
        desktop.add_files(vec![input]);
        let context = egui::Context::default();
        let wait_for_export = |desktop: &mut Desktop| {
            let timeout = std::time::Instant::now() + Duration::from_secs(20);
            while desktop.worker.is_some() && std::time::Instant::now() < timeout {
                desktop.poll_worker();
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(desktop.worker.is_none());
            assert!(desktop.error.is_none(), "{:?}", desktop.error);
        };

        desktop.start_export(&context);
        wait_for_export(&mut desktop);
        let result = desktop.results[0].as_ref().unwrap();
        assert!(
            result
                .revision_review
                .as_ref()
                .unwrap()
                .includes_deleted_text
        );
        let original_path = result.path.clone();
        let original = std::fs::read_to_string(&original_path).unwrap();
        assert!(original.contains("<del>"));

        let occupied = directory.path().join("原稿（最終版）.md");
        std::fs::write(&occupied, "Keep this file").unwrap();
        desktop.settings.kind = Kind::Html;
        desktop.start_final_export(&context, 0);
        wait_for_export(&mut desktop);

        let final_result = desktop.results[0].as_ref().unwrap();
        assert_eq!(
            final_result.path,
            directory.path().join("原稿（最終版 2）.md")
        );
        assert_eq!(final_result.kind, Kind::Markdown);
        assert!(final_result.revision_review.is_none());
        let final_text = std::fs::read_to_string(&final_result.path).unwrap();
        assert!(!final_text.contains("<del>") && !final_text.contains("<ins>"));
        assert_eq!(std::fs::read_to_string(original_path).unwrap(), original);
        assert_eq!(std::fs::read_to_string(occupied).unwrap(), "Keep this file");
    }

    #[test]
    fn package_estimate_uses_the_first_source_and_current_settings() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030");
        let mut desktop = Desktop::default();
        desktop.settings.kind = Kind::AiPackageDirectory;
        desktop.settings.package_chars = 128;
        desktop.add_files(vec![
            fixtures.join("workbook_base.xlsx"),
            fixtures.join("image_nospace.docx"),
        ]);
        assert_eq!(desktop.sources.len(), 2);
        let context = egui::Context::default();
        desktop.start_package_estimate(&context);
        let timeout = std::time::Instant::now() + Duration::from_secs(10);
        while desktop.review_job.is_some() && std::time::Instant::now() < timeout {
            desktop.poll_review();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!desktop.busy());
        let Some(ReviewWindow::Estimate(estimate)) = desktop.review else {
            panic!("Estimate was not shown: {:?}", desktop.review_error);
        };
        assert!(desktop.review_open);
        assert_eq!(estimate.format, docredock_rust::Format::Xlsx);
        assert_eq!(estimate.target_characters, 128);
    }

    #[test]
    fn comparison_job_opens_the_native_review_window_after_export() {
        let directory = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/image_nospace.docx");
        let output = docredock_rust::export_markdown(&source, directory.path(), false, false)
            .unwrap()
            .output_path;
        let context = egui::Context::default();
        let mut desktop = Desktop::default();
        desktop.start_review(&context, source, output, Vec::new(), None);
        let timeout = std::time::Instant::now() + Duration::from_secs(10);
        while desktop.review_job.is_some() && std::time::Instant::now() < timeout {
            desktop.poll_review();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(desktop.review_open, "{:?}", desktop.error);
        assert!(desktop.review.is_some());
        let mut frame = eframe::Frame::_new_kittest();
        let mut painted = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(950.0, 720.0),
                )),
                ..Default::default()
            },
            |ui| eframe::App::ui(&mut desktop, ui, &mut frame),
        );
        painted.textures_delta.clear();
        assert!(!painted.shapes.is_empty());
    }

    #[test]
    fn main_window_renders_and_consumes_a_unicode_drop_once() {
        #[derive(Debug)]
        struct Dropped(PathBuf);

        impl egui::DroppedFile for Dropped {
            fn path(&self) -> &Path {
                &self.0
            }

            fn bytes(&self) -> Result<Vec<u8>, String> {
                Err("Drop handling uses the original file path.".into())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("日本語の文書.docx");
        std::fs::write(&file, []).unwrap();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            dropped_files: vec![std::sync::Arc::new(Dropped(file.clone()))],
            ..Default::default()
        };
        let context = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let mut desktop = Desktop::default();
        let mut first = context.run_ui(input, |ui| eframe::App::ui(&mut desktop, ui, &mut frame));
        first.textures_delta.clear();
        assert!(!first.shapes.is_empty());
        assert_eq!(desktop.sources.len(), 1);
        assert_eq!(desktop.sources[0].path, file);
        let mut second = context.run_ui(egui::RawInput::default(), |ui| {
            eframe::App::ui(&mut desktop, ui, &mut frame)
        });
        second.textures_delta.clear();
        assert!(!second.shapes.is_empty());
        assert_eq!(desktop.sources.len(), 1);
        assert!(desktop.notice.is_none());
    }
}
