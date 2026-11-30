use std::{
    fmt::Write,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

use docredock_rust::ai_package_read;
use eframe::egui;

pub(crate) struct Report {
    path: PathBuf,
    assessment: Assessment,
    acknowledged: bool,
    selected: usize,
    query: String,
    worker: Option<Receiver<Result<Response, String>>>,
    result: Option<Result<Preview, String>>,
}

struct Assessment {
    identity: String,
    source: String,
    required: bool,
    parts: Vec<String>,
    report: Preview,
}

enum Request {
    Read(String),
    Search(String),
}

enum Response {
    Content(Preview),
    Refreshed(Assessment),
}

struct Preview {
    text: String,
    truncated: bool,
}

impl Preview {
    fn new(text: &str, truncated: bool) -> Self {
        let end = text.floor_char_boundary(text.len().min(192 << 10));
        Self {
            text: text[..end].to_owned(),
            truncated: truncated || end < text.len(),
        }
    }

    fn show(&self, ui: &mut egui::Ui, id: &str, height: f32) {
        egui::ScrollArea::vertical()
            .id_salt(id)
            .max_height(height)
            .show(ui, |ui| {
                ui.label(egui::RichText::new(&self.text).monospace());
            });
        if self.truncated {
            ui.label("表示上限に達しました。");
        }
    }
}

impl Request {
    fn run(&self, path: &Path, identity: &str, allow_review: bool) -> Result<Response, String> {
        let value = match self {
            Self::Read(part) => {
                ai_package_read::read_with_review_identity(path, part, identity, allow_review)
            }
            Self::Search(query) => {
                ai_package_read::search_with_review_identity(path, query, identity, allow_review)
            }
        }
        .map_err(|error| error.to_string())?;
        if value["status"] == "package-changed" || value["status"] == "review-required" {
            return Assessment::load(path).map(Response::Refreshed);
        }
        if value["status"] != "ok" {
            return Err("パッケージの応答を取得できません。".into());
        }
        let preview = match self {
            Self::Read(_) => {
                let markdown = value["markdown"].as_str().ok_or("本文を取得できません。")?;
                Preview::new(markdown, false)
            }
            Self::Search(_) => {
                let hits = value["matches"]
                    .as_array()
                    .ok_or("検索結果を取得できません。")?;
                if hits.is_empty() {
                    return Ok(Response::Content(Preview::new(
                        "一致する箇所がありません。",
                        false,
                    )));
                }
                let mut summary = String::new();
                for hit in hits {
                    let part = hit["part_id"].as_str().unwrap_or_default();
                    let _ = writeln!(summary, "{part}");
                    for line in hit["lines"].as_array().into_iter().flatten() {
                        let number = line["number"].as_u64().unwrap_or_default();
                        let text = line["text"].as_str().unwrap_or_default();
                        let _ = writeln!(summary, "  {number}  {text}");
                    }
                }
                Preview::new(&summary, value["truncated"].as_bool().unwrap_or(false))
            }
        };
        Ok(Response::Content(preview))
    }
}

impl Assessment {
    fn load(path: &Path) -> Result<Self, String> {
        let (report, identity) =
            ai_package_read::review_with_identity(path).map_err(|error| error.to_string())?;
        let required = report["review_required"]
            .as_bool()
            .ok_or("確認の要否を判定できません。")?;
        let parts = report["parts"]
            .as_array()
            .ok_or("パッケージの分割一覧を取得できません。")?
            .iter()
            .map(|part| part.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or("分割名を取得できません。")?;
        let body = report["review_markdown"]
            .as_str()
            .ok_or("確認レポートを取得できません。")?;
        Ok(Self {
            identity,
            source: report["source_file"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            required,
            parts,
            report: Preview::new(body, false),
        })
    }
}

impl Report {
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        Ok(Self {
            path: path.to_owned(),
            assessment: Assessment::load(path)?,
            acknowledged: false,
            selected: 1,
            query: String::new(),
            worker: None,
            result: None,
        })
    }

    pub(crate) fn part_count(&self) -> usize {
        self.assessment.parts.len()
    }

    pub(crate) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    pub(crate) fn poll(&mut self) {
        let Some(worker) = &self.worker else { return };
        let result = match worker.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("パッケージの処理が途中で終了しました。".into()),
        };
        self.worker = None;
        self.result = Some(match result {
            Ok(Response::Content(preview)) => Ok(preview),
            Ok(Response::Refreshed(assessment)) => {
                self.assessment = assessment;
                self.acknowledged = false;
                self.selected = 1;
                Err("パッケージの内容が変わったため、確認レポートを更新しました。".into())
            }
            Err(error) => {
                self.acknowledged = false;
                Err(error)
            }
        });
    }

    fn start(&mut self, context: &egui::Context, request: Request) {
        if self.busy() || (self.assessment.required && !self.acknowledged) {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let path = self.path.clone();
        let identity = self.assessment.identity.clone();
        let allow_review = self.assessment.required && self.acknowledged;
        let context = context.clone();
        self.result = None;
        match std::thread::Builder::new()
            .name("docredock-package-read".into())
            .spawn(move || {
                let _ = sender.send(request.run(&path, &identity, allow_review));
                context.request_repaint();
            }) {
            Ok(_) => self.worker = Some(receiver),
            Err(error) => {
                self.result = Some(Err(format!("パッケージの処理を開始できません。{error}")))
            }
        }
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, open: &mut bool) {
        egui::Window::new("AIパッケージ")
            .id(egui::Id::unique(("ai-package", &self.path)))
            .default_size(egui::vec2(600.0, 430.0))
            .open(open)
            .show(ui.ctx(), |ui| {
                if !self.assessment.source.is_empty() {
                    ui.strong(&self.assessment.source);
                }
                let required = self.assessment.required;
                let status = if required {
                    "共有前の確認が必要です。"
                } else {
                    "パッケージの検証が完了しました。"
                };
                ui.label(format!(
                    "{status} 本文の分割数は{}件です。",
                    self.part_count()
                ));
                egui::CollapsingHeader::new("確認レポート")
                    .id_salt(&self.assessment.identity)
                    .default_open(required)
                    .show(ui, |ui| {
                        self.assessment.report.show(ui, "package-report", 190.0)
                    });
                if required
                    && ui
                        .add_enabled(
                            !self.busy(),
                            egui::Checkbox::new(
                                &mut self.acknowledged,
                                "確認事項を読み、本文を表示する",
                            ),
                        )
                        .changed()
                {
                    self.result = None;
                }
                ui.add_enabled_ui(!self.busy() && (!required || self.acknowledged), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.query)
                                .hint_text("検索語")
                                .char_limit(4096),
                        );
                        if ui
                            .add_enabled(!self.query.trim().is_empty(), egui::Button::new("検索"))
                            .clicked()
                        {
                            self.start(ui.ctx(), Request::Search(self.query.clone()));
                        }
                    });
                    if self.part_count() > 0 {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("分割番号");
                            let count = self.part_count();
                            ui.add(egui::DragValue::new(&mut self.selected).range(1..=count));
                            let part = self.assessment.parts[self.selected - 1].clone();
                            ui.label(&part);
                            if ui.button("本文を読む").clicked() {
                                self.start(ui.ctx(), Request::Read(part));
                            }
                        });
                    }
                });
                if self.busy() {
                    ui.spinner();
                }
                match &self.result {
                    Some(Ok(result)) => result.show(ui, "package-result", 310.0),
                    Some(Err(message)) => {
                        ui.colored_label(crate::ERROR, message);
                    }
                    None => {}
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{Duration, Instant},
    };

    #[test]
    fn existing_package_reports_parts_and_returns_bounded_text() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/AiPackage/schema-1.0");
        let mut report = Report::load(&path).unwrap();
        let identity = &report.assessment.identity;
        assert!(
            report
                .assessment
                .parts
                .iter()
                .any(|part| part == "part-0001")
        );
        let Response::Content(search) = Request::Search("DocRedock".into())
            .run(&path, identity, false)
            .unwrap()
        else {
            panic!("expected search results")
        };
        assert!(search.text.contains("part-0001"));
        let Response::Content(read) = Request::Read("part-0001".into())
            .run(&path, identity, false)
            .unwrap()
        else {
            panic!("expected part text")
        };
        assert!(read.text.contains("DocRedock"));

        report.assessment.required = true;
        report.start(&egui::Context::default(), Request::Read("part-0001".into()));
        assert!(!report.busy());
        assert!(report.result.is_none());

        let long_preview = "日".repeat(100_000);
        let bounded = Preview::new(&long_preview, false);
        assert!(bounded.truncated);
        assert_eq!(bounded.text.len(), 192 << 10);
    }

    #[test]
    fn replacing_a_package_at_the_same_path_drops_its_review_allowance() {
        fn copy_tree(source: &Path, target: &Path) {
            fs::create_dir(target).unwrap();
            for entry in fs::read_dir(source).unwrap() {
                let entry = entry.unwrap();
                let output = target.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy_tree(&entry.path(), &output);
                } else {
                    fs::copy(entry.path(), output).unwrap();
                }
            }
        }

        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/AiPackage");
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("package");
        copy_tree(&fixtures.join("schema-1.0"), &path);
        let mut report = Report::load(&path).unwrap();
        let old_identity = report.assessment.identity.clone();
        report.assessment.required = true;
        report.acknowledged = true;
        fs::rename(&path, root.path().join("previous")).unwrap();
        copy_tree(&fixtures.join("schema-2.0"), &path);

        let read =
            ai_package_read::read_with_review_identity(&path, "part-0001", &old_identity, true)
                .unwrap();
        assert_eq!(read["status"], "package-changed");
        assert!(read.get("markdown").is_none());
        report.start(
            &egui::Context::default(),
            Request::Search("DocRedock".into()),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while report.busy() && Instant::now() < deadline {
            report.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!report.busy());
        assert_ne!(report.assessment.identity, old_identity);
        assert!(!report.acknowledged);
        assert!(matches!(&report.result, Some(Err(_))));
    }
}
