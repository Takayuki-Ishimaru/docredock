use eframe::egui::{self, Align2, Color32, Pos2, Rect, Stroke, StrokeKind, Vec2};
use std::sync::Arc;

pub struct ReviewPage {
    pub title: String,
    pub markdown: Arc<str>,
    pub matches_projection: bool,
    pub source_blocks: bool,
    pub blocks: Vec<ReviewBlock>,
    pub image: Option<egui::ColorImage>,
    pub preview_issue: Option<String>,
    pub regions: Vec<ReviewRegion>,
}

pub enum ReviewBlock {
    Paragraph(String),
    Table(Vec<Vec<String>>),
}

pub struct ReviewRegion {
    pub label: String,
    pub rect: [f32; 4],
}

#[derive(Clone, Copy)]
struct View {
    zoom: f32,
    pan: Vec2,
}

impl Default for View {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
        }
    }
}

impl View {
    fn fit(image: Vec2, viewport: Vec2) -> f32 {
        (viewport.x / image.x)
            .min(viewport.y / image.y)
            .min(1.0)
            .max(0.001)
    }

    fn zoom_at(&mut self, factor: f32, anchor: Vec2) {
        if factor.is_finite() && factor > 0.0 {
            let next = (self.zoom * factor).clamp(0.25, 16.0);
            self.pan = anchor - (anchor - self.pan) * (next / self.zoom);
            self.zoom = next;
        }
    }

    fn focus(&mut self, region: Rect, source: Vec2, viewport: Vec2) {
        let fit = Self::fit(source, viewport);
        let size = region.size() * source * fit;
        self.zoom = (0.85 * (viewport.x / size.x).min(viewport.y / size.y)).clamp(1.0, 16.0);
        self.pan = -(region.center().to_vec2() - Vec2::splat(0.5)) * source * (fit * self.zoom);
    }
}

pub struct ReviewWindow {
    pages: Vec<ReviewPage>,
    page: usize,
    texture: Option<egui::TextureHandle>,
    raw: bool,
    highlights: bool,
    active_region: Option<usize>,
    view: View,
}

impl ReviewWindow {
    pub fn new(pages: Vec<ReviewPage>) -> Self {
        Self {
            pages,
            page: 0,
            texture: None,
            raw: false,
            highlights: true,
            active_region: None,
            view: View::default(),
        }
    }

    fn select_page(&mut self, next: usize) {
        if next != self.page && next < self.pages.len() {
            self.page = next;
            self.view = View::default();
            self.texture = None;
            self.active_region = None;
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, open: &mut bool) {
        egui::Window::new("比較レビュー")
            .default_size(Vec2::new(850.0, 540.0))
            .open(open)
            .show(ui.ctx(), |ui| self.content(ui));
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        if self.pages.is_empty() {
            ui.label("比較できるページがありません。");
            return;
        }
        let mut next = self.page;
        ui.horizontal(|ui| {
            ui.label("対象");
            egui::ComboBox::from_id_salt("review-page").show_index(
                ui,
                &mut next,
                self.pages.len(),
                |index| self.pages[index].title.as_str(),
            );
            ui.selectable_value(&mut self.raw, false, "読み取り表示");
            ui.selectable_value(&mut self.raw, true, "Markdown");
        });
        self.select_page(next);
        ui.separator();
        ui.columns(2, |columns| {
            self.original(&mut columns[0]);
            let page = &self.pages[self.page];
            columns[1].strong("書き出した内容");
            egui::ScrollArea::vertical()
                .id_salt("review-content")
                .show(&mut columns[1], |ui| {
                    if !page.matches_projection {
                        ui.label(
                            "投影内容と一致しないため、保存したMarkdown全体を表示しています。",
                        );
                    }
                    if self.raw || !page.matches_projection {
                        show_text(ui, &page.markdown, true);
                    } else {
                        show_blocks(ui, &page.blocks);
                    }
                });
        });
    }

    fn original(&mut self, ui: &mut egui::Ui) {
        let page = &self.pages[self.page];
        if page.source_blocks {
            ui.strong("原本から抽出した本文");
            egui::ScrollArea::vertical()
                .id_salt("review-source-blocks")
                .show(ui, |ui| {
                    show_blocks(ui, &page.blocks);
                });
            return;
        }
        ui.strong("原本プレビュー");
        let Some(image) = page.image.as_ref() else {
            ui.label("このページの原本画像はありません。");
            if let Some(reason) = &page.preview_issue {
                ui.label(reason);
            }
            return;
        };
        let texture = self.texture.get_or_insert_with(|| {
            ui.ctx().load_texture(
                "docredock-review-original",
                image.clone(),
                egui::TextureOptions::LINEAR,
            )
        });
        let (mut zoom_factor, mut reposition) = (1.0, false);
        ui.horizontal_wrapped(|ui| {
            if ui.button("拡大").clicked() {
                zoom_factor = 1.25;
            }
            if ui.button("縮小").clicked() {
                zoom_factor = 0.8;
            }
            if ui.button("全体").clicked() {
                self.view = View::default();
            }
            if !page.regions.is_empty() {
                ui.checkbox(&mut self.highlights, "枠を表示");
            }
        });
        if !page.regions.is_empty() && self.highlights {
            let selected = self
                .active_region
                .and_then(|index| page.regions.get(index))
                .map_or("領域を選択", |region| region.label.as_str());
            egui::ComboBox::from_id_salt("review-region")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for (index, region) in page.regions.iter().enumerate().take(500) {
                        if ui
                            .selectable_label(self.active_region == Some(index), &region.label)
                            .clicked()
                        {
                            self.active_region = Some(index);
                            reposition = true;
                        }
                    }
                });
        }
        let viewport = Vec2::new(
            ui.available_width().max(80.0),
            ui.available_height().clamp(220.0, 430.0),
        );
        let (canvas, response) = ui.allocate_exact_size(viewport, egui::Sense::drag());
        let source_size = texture.size_vec2();
        if reposition
            && let Some(region) = self
                .active_region
                .and_then(|index| page.regions.get(index))
                .and_then(|region| normalized_rect(region.rect))
        {
            self.view.focus(region, source_size, viewport);
        }
        let mut anchor = Vec2::ZERO;
        if response.hovered() {
            let pinch = ui.input(|input| input.zoom_delta());
            if pinch != 1.0 && pinch.is_finite() {
                zoom_factor *= pinch;
                anchor = response
                    .hover_pos()
                    .map_or(Vec2::ZERO, |point| point - canvas.center());
            }
        }
        self.view.zoom_at(zoom_factor, anchor);
        if response.dragged() {
            self.view.pan += response.drag_delta();
        }
        let picture_size = source_size * (View::fit(source_size, viewport) * self.view.zoom);
        let pan_limit = (picture_size + viewport) * 0.5 - Vec2::splat(15.0);
        self.view.pan = self.view.pan.clamp(-pan_limit, pan_limit);
        let picture = Rect::from_center_size(canvas.center() + self.view.pan, picture_size);
        let paint = ui.painter().with_clip_rect(canvas);
        paint.rect_filled(canvas, 4.0, Color32::from_gray(231));
        paint.image(
            texture.id(),
            picture,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        if self.highlights {
            for (index, region) in page.regions.iter().enumerate() {
                if let Some(boxed) = normalized_rect(region.rect) {
                    let mapped = Rect::from_min_max(
                        picture.min + boxed.min.to_vec2() * picture.size(),
                        picture.min + boxed.max.to_vec2() * picture.size(),
                    );
                    let active = self.active_region == Some(index);
                    let line = Stroke::new(
                        if active { 2.5 } else { 1.0 },
                        Color32::from_rgb(194, 40, 58),
                    );
                    paint.rect_stroke(mapped, 0.0, line, StrokeKind::Middle);
                }
            }
        }
        if picture.intersect(canvas).is_negative() {
            paint.text(
                canvas.center(),
                Align2::CENTER_CENTER,
                "全体ボタンで表示を戻せます。",
                egui::FontId::proportional(13.0),
                Color32::DARK_GRAY,
            );
        }
    }
}

fn normalized_rect([x, y, w, h]: [f32; 4]) -> Option<Rect> {
    if ![x, y, w, h].iter().all(|value| value.is_finite()) || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let start = Pos2::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
    let end = Pos2::new((x + w).clamp(0.0, 1.0), (y + h).clamp(0.0, 1.0));
    (end.x > start.x && end.y > start.y).then_some(Rect::from_min_max(start, end))
}

fn show_text(ui: &mut egui::Ui, text: &str, monospace: bool) {
    let text_preview = &text[..text.floor_char_boundary(text.len().min(192 << 10))];
    let text_style = egui::RichText::new(text_preview);
    ui.label(if monospace {
        text_style.monospace()
    } else {
        text_style
    });
    if text_preview.len() < text.len() {
        ui.label("残りの内容は保存したMarkdownで確認できます。");
    }
}

fn show_blocks(ui: &mut egui::Ui, blocks: &[ReviewBlock]) {
    if blocks.is_empty() {
        ui.label("このページに書き出した本文はありません。");
    }
    for (index, block) in blocks.iter().enumerate().take(300) {
        match block {
            ReviewBlock::Paragraph(text) => show_text(ui, text, false),
            ReviewBlock::Table(rows) => {
                egui::ScrollArea::horizontal()
                    .id_salt(("comparison-table", index))
                    .show(ui, |ui| {
                        egui::Grid::new(("comparison-grid", index))
                            .striped(true)
                            .show(ui, |ui| {
                                for row in rows.iter().take(100) {
                                    for cell in row.iter().take(24) {
                                        ui.label(
                                            &cell[..cell.floor_char_boundary(cell.len().min(1024))],
                                        );
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                if rows.len() > 100 || rows.iter().any(|row| row.len() > 24) {
                    ui.label("表の続きはMarkdownで確認できます。");
                }
            }
        }
    }
    if blocks.len() > 300 {
        ui.label("本文の続きはMarkdownで確認できます。");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_highlights_and_clamps_partial_regions() {
        assert!(normalized_rect([f32::NAN, 0.0, 1.0, 1.0]).is_none());
        assert!(normalized_rect([1.0, 0.0, 0.5, 0.5]).is_none());
        assert_eq!(
            normalized_rect([-0.5, 0.5, 1.0, 1.0]).unwrap(),
            Rect::from_min_max(Pos2::new(0.0, 0.5), Pos2::new(0.5, 1.0))
        );
    }

    #[test]
    fn zoom_preserves_pointer_location_and_focus_centers_region() {
        let mut view = View::default();
        let anchor = Vec2::new(31.0, 18.0);
        view.zoom_at(2.0, anchor);
        assert_eq!(view.pan, -anchor);
        let region = normalized_rect([0.0, 0.0, 0.1, 0.1]).unwrap();
        view.focus(region, Vec2::splat(100.0), Vec2::splat(100.0));
        assert!(view.pan.x > 0.0);
        assert!(view.zoom > 1.0);
    }

    #[test]
    fn renders_comparison_with_one_texture_and_switches_to_text_only() {
        let context = egui::Context::default();
        let make_page = |image| ReviewPage {
            title: "検証".into(),
            markdown: "Markdown".into(),
            matches_projection: true,
            source_blocks: false,
            blocks: vec![ReviewBlock::Paragraph("本文".into())],
            image,
            preview_issue: None,
            regions: Vec::new(),
        };
        let mut review = ReviewWindow::new(vec![
            make_page(Some(egui::ColorImage::from_rgba_unmultiplied(
                [1, 1],
                &[255; 4],
            ))),
            make_page(None),
        ]);
        let run = |review: &mut ReviewWindow| {
            let mut frame = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))),
                    ..Default::default()
                },
                |ui| review.content(ui),
            );
            frame.textures_delta.clear();
            frame
        };
        assert!(!run(&mut review).shapes.is_empty());
        assert!(review.texture.is_some());
        review.select_page(1);
        assert!(!run(&mut review).shapes.is_empty());
        assert!(review.texture.is_none());
    }
}
