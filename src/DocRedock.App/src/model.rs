#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    Docx,
    Xlsx,
    Pptx,
    Pdf,
}

impl Format {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Pptx => "pptx",
            Self::Pdf => "pdf",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Block {
    Paragraph(String),
    PptxText(crate::office::pptx_formatting::PptxText),
    Table(Vec<Vec<String>>),
    RevisionParagraph(crate::word_revisions::RevisionText),
    RevisionTable(Vec<Vec<crate::word_revisions::RevisionText>>),
    WordBreak(WordBreak),
    Picture(crate::markdown_assets::Picture),
    Diagram(crate::visual_inference::Diagram),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WordBreak {
    Page,
    Portrait,
    Landscape,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Section {
    pub title: Option<String>,
    pub blocks: Vec<Block>,
}

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
