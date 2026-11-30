use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use docredock_rust::{
    ContentPolicy, DocumentProjection, Error, ReadOptions, ai_package, export_document_markdown_to,
    export_targets, html, ocr, read_document_with_options,
    roundtrip_export::{self, Profile, SidecarForm},
    visual_inference::VisualInferenceMode,
    word_revisions::RevisionMode,
};
use unicode_normalization::UnicodeNormalization;

use crate::workflow::{Source, file_name, has_extension};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Kind {
    #[default]
    Markdown,
    Html,
    AiPackageDirectory,
    AiPackage,
    RoundTrip,
    Audit,
}

impl Kind {
    pub(crate) const ALL: [Self; 6] = [
        Self::Markdown,
        Self::Html,
        Self::AiPackageDirectory,
        Self::AiPackage,
        Self::RoundTrip,
        Self::Audit,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Markdown => "閲覧用Markdown",
            Self::Html => "閲覧用HTML",
            Self::AiPackageDirectory => "AI向けパッケージ（フォルダー）",
            Self::AiPackage => "AI向けパッケージ（ZIP）",
            Self::RoundTrip => "往復変換 Markdown + .drmd",
            Self::Audit => "監査用 Markdown + .drmd",
        }
    }

    pub(crate) fn profile(self) -> Option<Profile> {
        match self {
            Self::RoundTrip => Some(Profile::RoundTrip),
            Self::Audit => Some(Profile::Audit),
            _ => None,
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Markdown | Self::RoundTrip | Self::Audit => ".md",
            Self::Html => ".html",
            Self::AiPackageDirectory => ".ai-package",
            Self::AiPackage => ".ai-package.zip",
        }
    }

    pub(crate) fn reviewable(self) -> bool {
        self.suffix() == ".md"
    }

    pub(crate) fn is_package(self) -> bool {
        matches!(self, Self::AiPackageDirectory | Self::AiPackage)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Options {
    pub kind: Kind,
    pub html_layout: html::Layout,
    pub package_chars: usize,
    pub package_row_blocks: bool,
    pub sidecar: SidecarForm,
    pub allow_pdf: bool,
    pub ocr_pdf: bool,
    pub ocr_language: String,
    pub overwrite: bool,
    pub keep_extension: bool,
    pub content_policy: ContentPolicy,
    pub word_revisions: Option<RevisionMode>,
    pub allow_revision_sharing: bool,
    pub visual_inference: VisualInferenceMode,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            kind: Kind::Markdown,
            html_layout: html::Layout::Auto,
            package_chars: 12_000,
            package_row_blocks: false,
            sidecar: SidecarForm::Directory,
            allow_pdf: true,
            ocr_pdf: false,
            ocr_language: String::new(),
            overwrite: false,
            keep_extension: false,
            content_policy: ContentPolicy::Visible,
            word_revisions: None,
            allow_revision_sharing: false,
            visual_inference: VisualInferenceMode::Safe,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Job {
    source: PathBuf,
    destination: PathBuf,
    sheets: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Completed {
    pub path: PathBuf,
    pub kind: Kind,
    pub sidecar: Option<PathBuf>,
    pub warnings: Vec<String>,
    pub(crate) package_size: Option<ai_package::PackageSize>,
    pub(crate) sheets: Vec<String>,
    pub(crate) ocr_language: Option<String>,
    pub(crate) revision_review: Option<RevisionReview>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RevisionReview {
    pub(crate) includes_deleted_text: bool,
    settings: Options,
}

impl Completed {
    pub(crate) fn plan_final(&self, source: &Path) -> Result<(Options, Job), String> {
        let review = self
            .revision_review
            .as_ref()
            .ok_or("共有を確認する変更履歴はありません。")?;
        let mut settings = review.settings.clone();
        settings.word_revisions = Some(RevisionMode::Final);
        settings.allow_revision_sharing = false;
        settings.overwrite = false;
        let folder = self.path.parent();
        let mut number = 1;
        loop {
            let suffix = if number == 1 {
                format!("（最終版）{}", settings.kind.suffix())
            } else {
                format!("（最終版 {number}）{}", settings.kind.suffix())
            };
            let destination =
                export_targets::output_path(source, folder, &suffix, settings.keep_extension)?;
            match std::fs::symlink_metadata(&destination) {
                Ok(_) => {
                    number += 1;
                    continue;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => {
                    return Err(format!(
                        "保存先を確認できません。{} {error}",
                        destination.display()
                    ));
                }
            }
            let source = source.to_owned();
            export_targets::validate(std::slice::from_ref(&source), [destination.clone()])?;
            return Ok((
                settings,
                Job {
                    source,
                    destination,
                    sheets: self.sheets.clone(),
                },
            ));
        }
    }
}

impl Options {
    pub(crate) fn package_options<'a>(
        &self,
        sheets: &'a [String],
    ) -> ai_package::ProjectionOptions<'a> {
        ai_package::ProjectionOptions {
            sheets,
            target_chars: self.package_chars,
            table_row_blocks: self.package_row_blocks,
            token_estimate_multiplier: 1.0,
            sanitized: self.content_policy == ContentPolicy::Sanitized,
            ocr: None,
            folder: self.kind == Kind::AiPackageDirectory,
        }
    }

    pub(crate) fn read_options(&self) -> ReadOptions {
        let content_policy = self.content_policy;
        let revisions =
            self.word_revisions
                .unwrap_or(if content_policy == ContentPolicy::Sanitized {
                    RevisionMode::Final
                } else {
                    RevisionMode::Markup
                });
        ReadOptions {
            content_policy,
            revisions,
            allow_revision_sharing: self.allow_revision_sharing,
            visual_inference: self.visual_inference,
            ..ReadOptions::default()
        }
    }

    pub(crate) fn plan(
        &self,
        sources: &[Source],
        destination: Option<&Path>,
    ) -> Result<Vec<Job>, String> {
        if sources.is_empty() {
            return Err("変換する文書を追加してください。".into());
        }
        let mut targets = Vec::new();
        let mut portable_names = HashMap::new();
        let mut inputs = Vec::new();
        let mut jobs = Vec::with_capacity(sources.len());
        for source in sources {
            let path = &source.path;
            if !self.allow_pdf && has_extension(path, "pdf") {
                return Err(format!(
                    "PDFを含めるには設定をオンにしてください。{}",
                    file_name(path)
                ));
            }
            if self.kind.profile().is_some() && !source.sheets.is_empty() {
                return Err(format!(
                    "{} のシートを全件に戻してください。往復変換と監査用出力はブック全体を保存します。",
                    file_name(path)
                ));
            }
            let mut target = export_targets::output_path(
                path,
                destination,
                self.kind.suffix(),
                self.keep_extension,
            )?;
            if self.kind.is_package() && (!self.overwrite || self.kind == Kind::AiPackageDirectory)
            {
                let mut number = 2u64;
                loop {
                    match std::fs::symlink_metadata(&target) {
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                        Err(error) => {
                            return Err(format!(
                                "保存先を確認できません。{} {error}",
                                target.display()
                            ));
                        }
                    }
                    target = export_targets::output_path(
                        path,
                        destination,
                        &format!(" ({number}){}", self.kind.suffix()),
                        self.keep_extension,
                    )?;
                    number += 1;
                }
            }
            let companion = self.kind.profile().map(|_| target.with_extension("drmd"));
            for output in std::iter::once(&target).chain(companion.as_ref()) {
                let folder = output
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                let folder = folder
                    .canonicalize()
                    .or_else(|_| std::path::absolute(folder))
                    .map_err(|error| error.to_string())?;
                let name = file_name(output);
                let key = (folder, name.to_lowercase().nfc().collect::<String>());
                if let Some(first) = portable_names.insert(key, path) {
                    return Err(format!(
                        "「{}」と「{}」の出力名が「{name}」で重複します。元の拡張子を残すか、一覧を変更してください。",
                        first.display(),
                        path.display()
                    ));
                }
                targets.push(output.to_path_buf());
            }
            inputs.push(path.clone());
            jobs.push(Job {
                source: path.clone(),
                destination: target,
                sheets: source.sheets.clone(),
            });
        }
        export_targets::validate(&inputs, targets)?;
        Ok(jobs)
    }

    pub(crate) fn convert(&self, job: Job) -> Result<Completed, Error> {
        let Job {
            source,
            destination,
            sheets,
        } = job;
        let language = (self.kind == Kind::Markdown
            && self.allow_pdf
            && self.ocr_pdf
            && self.content_policy != ContentPolicy::Sanitized
            && has_extension(&source, "pdf"))
        .then(|| self.ocr_language.trim())
        .map(|language| if language.is_empty() { "eng" } else { language });
        let mut result = Completed {
            path: destination,
            kind: self.kind,
            sidecar: None,
            warnings: Vec::new(),
            package_size: None,
            sheets,
            ocr_language: language.map(str::to_owned),
            revision_review: None,
        };
        if let Some(profile) = self.kind.profile() {
            let roundtrip = roundtrip_export::export_roundtrip_to(
                &source,
                &result.path,
                self.allow_pdf,
                self.overwrite,
                profile,
                self.sidecar,
            )?;
            result.path = roundtrip.output_path;
            result.sidecar = Some(roundtrip.sidecar_path);
            result.warnings = roundtrip.warnings;
            return Ok(result);
        }
        let read_options = self.read_options();
        let (written, revisions) = match self.kind {
            Kind::Markdown => {
                let projection = if let Some(language) = language {
                    ocr::read_scanned_pdf(&source, language)
                        .map(DocumentProjection::from_document)?
                } else {
                    read_document_with_options(
                        &source,
                        self.allow_pdf,
                        &result.sheets,
                        read_options,
                    )?
                };
                result.warnings.extend(
                    projection
                        .diagnostics(read_options.revisions)
                        .iter()
                        .filter_map(diagnostic_message),
                );
                let written = export_document_markdown_to(
                    &source,
                    &result.path,
                    self.overwrite,
                    &projection.document,
                )?
                .0;
                (written, projection.revisions)
            }
            Kind::Html => {
                let (written, diagnostics, revisions) = html::export_html_to_with_options(
                    &source,
                    &result.path,
                    self.allow_pdf,
                    self.overwrite,
                    self.html_layout,
                    &result.sheets,
                    read_options,
                )?;
                result
                    .warnings
                    .extend(diagnostics.iter().filter_map(diagnostic_message));
                (written, revisions)
            }
            Kind::AiPackage | Kind::AiPackageDirectory => {
                let folder = self.kind == Kind::AiPackageDirectory;
                let projection = ai_package::export_with_read_options(
                    &source,
                    &result.path,
                    self.allow_pdf,
                    self.overwrite && !folder,
                    self.package_options(&result.sheets),
                    read_options,
                )?;
                result
                    .warnings
                    .extend(projection.diagnostics.iter().filter_map(diagnostic_message));
                result.package_size = Some(projection.size);
                (projection.export, projection.revisions)
            }
            Kind::RoundTrip | Kind::Audit => unreachable!("profiles handled above"),
        };
        result.path = written.output_path;
        if revisions.sharing_required(read_options.revisions) {
            result.revision_review = Some(RevisionReview {
                includes_deleted_text: revisions.deleted_text_present,
                settings: self.clone(),
            });
        }
        Ok(result)
    }
}

fn diagnostic_message(diagnostic: &serde_json::Value) -> Option<String> {
    if diagnostic["severity"].as_str() != Some("warning") {
        return None;
    }
    match diagnostic["code"].as_str() {
        Some("TrackedRevisionsPresent" | "DeletedRevisionContentIncluded") => None,
        Some("HiddenContentIncluded") => {
            Some("非表示内容を含みます。共有前に確認してください。".into())
        }
        _ => diagnostic["message"].as_str().map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::add_sources;

    #[test]
    fn batch_preserves_portable_names_across_formats_and_can_append_extensions() {
        let root = tempfile::tempdir().unwrap();
        let paths = [
            root.path().join("予算ガ.docx"),
            root.path().join("予算カ\u{3099}.xlsx"),
        ];
        for path in &paths {
            std::fs::write(path, []).unwrap();
        }
        let mut inputs = Vec::new();
        add_sources(&mut inputs, paths);
        let mut options = Options {
            kind: Kind::AiPackage,
            ..Default::default()
        };
        assert!(options.plan(&inputs, None).unwrap_err().contains("重複"));
        options.keep_extension = true;
        let jobs = options.plan(&inputs, None).unwrap();
        assert!(jobs[0].destination.ends_with("予算ガ.docx.ai-package.zip"));
        assert!(
            jobs[1]
                .destination
                .ends_with("予算カ\u{3099}.xlsx.ai-package.zip")
        );
    }

    #[test]
    fn plans_companion_collisions_before_writing_any_roundtrip_output() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("文書.docx");
        std::fs::write(&source, b"input bytes").unwrap();
        let unsafe_sidecar = root.path().join("文書.drmd");
        std::fs::hard_link(&source, &unsafe_sidecar).unwrap();
        let mut inputs = Vec::new();
        add_sources(&mut inputs, [source.clone()]);
        let options = Options {
            kind: Kind::RoundTrip,
            overwrite: true,
            ..Default::default()
        };
        assert!(options.plan(&inputs, None).is_err());
        assert_eq!(std::fs::read(source).unwrap(), b"input bytes");
        assert!(!root.path().join("文書.md").exists());
    }

    #[test]
    fn pdf_selection_is_enabled_by_default_and_can_be_disabled() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("文書.PDF");
        std::fs::write(&source, []).unwrap();
        let mut inputs = Vec::new();
        add_sources(&mut inputs, [source]);
        assert!(Options::default().plan(&inputs, None).is_ok());
        assert!(
            Options {
                allow_pdf: false,
                ..Default::default()
            }
            .plan(&inputs, None)
            .unwrap_err()
            .contains("PDF")
        );
    }

    #[test]
    fn format_aware_job_exports_html_package_and_roundtrip() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/image_nospace.docx");
        let source = root.path().join("テスト.docx");
        std::fs::copy(fixture, &source).unwrap();
        let mut inputs = Vec::new();
        add_sources(&mut inputs, [source]);
        for kind in [
            Kind::Html,
            Kind::AiPackage,
            Kind::AiPackageDirectory,
            Kind::RoundTrip,
        ] {
            let options = Options {
                kind,
                sidecar: SidecarForm::Zip,
                ..Default::default()
            };
            let job = options.plan(&inputs, None).unwrap().pop().unwrap();
            let exported = options.convert(job).unwrap();
            assert_eq!(exported.kind, kind);
            assert_eq!(exported.path.is_dir(), kind == Kind::AiPackageDirectory);
            assert_eq!(exported.path.is_file(), kind != Kind::AiPackageDirectory);
            match kind {
                Kind::Html => assert!(
                    std::fs::read_to_string(exported.path)
                        .unwrap()
                        .contains("<html")
                ),
                Kind::AiPackage | Kind::AiPackageDirectory => {
                    let report = crate::package_review::Report::load(&exported.path).unwrap();
                    let size = exported.package_size.as_ref().unwrap();
                    assert!(report.part_count() > 0);
                    assert_eq!(report.part_count(), size.part_count);
                    assert!(size.document_characters > 0);
                    assert!(size.maximum_part_characters <= size.total_part_characters);
                    let suffix = kind.suffix();
                    assert!(exported.path.ends_with(format!("テスト{suffix}")));
                    let next = options.plan(&inputs, None).unwrap().pop().unwrap();
                    assert!(next.destination.ends_with(format!("テスト (2){suffix}")));
                    let second = options.convert(next).unwrap();
                    assert!(exported.path.exists() && second.path.exists());
                }
                Kind::RoundTrip => assert!(exported.sidecar.unwrap().is_file()),
                _ => unreachable!(),
            }
        }
    }
}
