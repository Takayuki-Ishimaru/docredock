use std::path::PathBuf;

use docredock_rust::source::{self, Selector};
use eframe::egui;

pub(crate) struct SheetPicker {
    pub source: PathBuf,
    sheets: Vec<(String, bool)>,
}

impl SheetPicker {
    pub(crate) fn load(source: PathBuf, selection: &[String]) -> Result<Self, String> {
        let inventory = source::read(&source, Selector::Inventory, false, 0, 1)
            .map_err(|error| format!("シートを確認できませんでした。{error}"))?;
        let all = inventory
            .data
            .get("sheets")
            .and_then(|value| value.as_array())
            .ok_or("Excelのシート一覧を取得できませんでした。")?;
        let mut sheets = Vec::new();
        for sheet in all {
            let hidden = sheet
                .get("hidden")
                .and_then(|value| value.as_bool())
                .ok_or("シートの表示設定を確認できません。")?;
            let name = sheet
                .get("name")
                .and_then(|value| value.as_str())
                .ok_or("シート名を確認できません。")?;
            if !hidden {
                sheets.push((
                    name.to_owned(),
                    selection.is_empty() || selection.iter().any(|selected| selected == name),
                ));
            }
        }
        if sheets.is_empty() {
            return Err("表示されているシートがありません。".into());
        }
        Ok(Self { source, sheets })
    }

    fn selection(&self) -> Vec<String> {
        if self.sheets.iter().all(|(_, selected)| *selected) {
            Vec::new()
        } else {
            self.sheets
                .iter()
                .filter(|(_, selected)| *selected)
                .map(|(name, _)| name.clone())
                .collect()
        }
    }

    pub(crate) fn show(&mut self, context: &egui::Context, open: &mut bool) -> Option<Vec<String>> {
        let mut apply = false;
        egui::Window::new("書き出すシートを選択")
            .open(open)
            .collapsible(false)
            .resizable(true)
            .show(context, |ui| {
                ui.label(crate::workflow::file_name(&self.source));
                ui.horizontal(|ui| {
                    if ui.button("すべて選択").clicked() {
                        for (_, selected) in &mut self.sheets {
                            *selected = true;
                        }
                    }
                    if ui.button("選択を外す").clicked() {
                        for (_, selected) in &mut self.sheets {
                            *selected = false;
                        }
                    }
                });
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        for (name, selected) in &mut self.sheets {
                            ui.checkbox(selected, name.as_str());
                        }
                    });
                let selected = self.sheets.iter().filter(|(_, selected)| *selected).count();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(selected > 0, egui::Button::new("適用"))
                        .clicked()
                    {
                        apply = true;
                    }
                    ui.label(format!("{} / {} シート", selected, self.sheets.len()));
                });
            });
        if apply {
            *open = false;
            Some(self.selection())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workbook_selection_uses_native_inventory_names_and_order() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/DocRedock.Tests/Fixtures/Xlsx/schedule-arrows.xlsx");
        let mut all = SheetPicker::load(source.clone(), &[]).unwrap();
        assert!(all.sheets.len() > 1);
        assert!(all.selection().is_empty());
        let name = all.sheets[0].0.clone();
        for (_, selected) in &mut all.sheets[1..] {
            *selected = false;
        }
        assert_eq!(all.selection(), [name.clone()]);
        assert_eq!(
            SheetPicker::load(source, &[name.clone()])
                .unwrap()
                .selection(),
            [name]
        );
    }
}
