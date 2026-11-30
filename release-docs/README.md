# DocRedock リリース文書

日本語 | [English](README.en.md)

版ごとのリリースノートと版に依存しない公開手順です。利用者向け入口は [README.ja.md](../README.ja.md) です。

## 最新版

### v0.5.0 Public Beta

- [v0.5.0 リリースノート](RELEASE_NOTES_v0.5.0.md)
- デスクトップ・CLI・MCP を Rust 版に切り替え、Office の図や PDF の文字の変換を改善

## 公開済みリリース

### v0.4.1 Public Beta

- [v0.4.1 リリースノート](RELEASE_NOTES_v0.4.1.md)
- OfficeのHTML表示、Excelのレビュー用出力、AI連携の原本確認を改善

### v0.4.0 Public Beta

- [v0.4.0 リリースノート](RELEASE_NOTES_v0.4.0.md)
- [変換比較・HTML出力レポート](CONVERSION_REPORT_v0.4.0.md)
- 閲覧用HTMLとAI連携での原本確認を追加。Officeの図とPDFの読み取りを改善しました。

### v0.3.12 Public Beta

- [v0.3.12 リリースノート](RELEASE_NOTES_v0.3.12.md)
- CLIとOCRの診断、Excelの再計算待ちの通知、検索とMCPの出典表示を改善

### v0.3.11 Public Beta

- [v0.3.11 リリースノート](RELEASE_NOTES_v0.3.11.md)
- PDFとOfficeの変換、AI向けパッケージの分割と検索を改善
- MCPクライアントからのローカル変換とパッケージの確認に対応

### v0.3.10 Public Beta

- [v0.3.10 リリースノート](RELEASE_NOTES_v0.3.10.md)
- PDFの読み順と原本確認、Officeの表・グラフの出力を改善
- CLIの複数文書変換と共有前の確認を改善

### v0.3.9 Public Beta

- [v0.3.9 リリースノート](RELEASE_NOTES_v0.3.9.md)
- PDFの読み順・段落・結合セルを持つ表とページをまたぐ表の表示を改善
- Wordのコードとグラフ値を保持し、CLI・GUIの操作と概算トークン数を改善

### v0.3.8 Public Beta

- [v0.3.8 リリースノート](RELEASE_NOTES_v0.3.8.md)
- AI向けパッケージの読み取り・検索結果に保存済みの概算トークン数と倍率を追加
- OCR入力の読み込み量を制限し、OCR・Mermaid描画のタイムアウトとキャンセルを改善

### v0.3.7 Public Beta

- [v0.3.7 リリースノート](RELEASE_NOTES_v0.3.7.md)
- PDFの表の記号と図形ラベルの取り違えを修正
- Wordの変更履歴の共有前確認を変換結果の要約に表示
- CLI・APIのAI向けパッケージ出力に概算トークン数の倍率指定を追加

### v0.3.6 Public Beta

- [v0.3.6 リリースノート](RELEASE_NOTES_v0.3.6.md)
- 失敗・キャンセル・並行実行時の既存Markdownと画像フォルダーの保護を改善
- 入力文書を含む出力フォルダーの置き換えを拒否し、GUIの重複回避を改善
- Wordの並行変換で変更履歴の設定が干渉する問題を修正

### v0.3.5 Public Beta

- [v0.3.5 リリースノート](RELEASE_NOTES_v0.3.5.md)
- Wordのセル削除後に残る表の文字と図形の文字を保持し、列対応が不明な場合は原本照合を案内
- 検証済みの確認レポート取得と非表示内容の任意確認を追加
- GUIの確認状態表示・パッケージ切替とCLI単一分割読み取りを改善

### v0.3.4 Public Beta

- [v0.3.4 リリースノート](RELEASE_NOTES_v0.3.4.md)
- AI向けパッケージをGUI・CLIで検索し、検証と確認を経て分割本文を読み取り
- 分割サイズの見積もりと実際の結果を表示
- Wordの変更履歴を選択可能にし、report schema 1.2へ共有確認を追加

### v0.3.3 Public Beta

- [v0.3.3 リリースノート](RELEASE_NOTES_v0.3.3.md)
- Office／PDFの下線・取り消し線、文字と読み順を改善
- Wordの変更履歴表示、Excelの条件付き取り消し線、要確認時の終了オプションを追加
- AIパッケージの読み取りを強化し、表の注記を再掲。manifest schema 2.2へ更新

### v0.3.2 Public Beta

- [v0.3.2 リリースノート](RELEASE_NOTES_v0.3.2.md)
- Excelの表の区切り・見出しと、変換結果の確認案内を改善
- AI向けパッケージに大きなExcelの表を行単位で分割するオプションを追加
- manifest schema 2.1、report schema 1.1へ更新。互換性と制約はリリースノートに記載

### v0.3.1 Public Beta

- [v0.3.1 リリースノート](RELEASE_NOTES_v0.3.1.md)
- Excelの独立した表の分離、PDFの段組みの読み順、Wordの実験的な往復編集を修正
- AI向けパッケージの出典情報を整理し、分割本文に章・節の位置を追加
- manifest schemaを2.0へ更新。直接読む連携ツール向けの変更点をリリースノートに記載

### v0.3.0 Public Beta

- [v0.3.0 リリースノート](RELEASE_NOTES_v0.3.0.md)
- AI向けパッケージをGUI・CLI・APIに追加し、全文・意味を保った分割・画像・確認事項・出典とハッシュをフォルダー／ZIPに保存
- Wordの見出し・グラフ・画像表示、Excelの表、PowerPointの複数行ラベルを改善
- PDFの不要な図形警告を抑え、原本照合と非表示内容の共有前確認を区別

### v0.2.12 Public Beta

- [v0.2.12 リリースノート](RELEASE_NOTES_v0.2.12.md)
- PDFでページと描画部品が同じ名前で別々のフォントを使うと別の文字に変換されていた問題を修正
- 表示範囲の完全に外側にある文字や、非表示と判定できたレイヤーの文字を既定の出力から除外
- 照合画面の強調表示の切替と、LibreOffice等で作成したPDFの変換エラーの修正

### v0.2.11 Public Beta

- [v0.2.11 リリースノート](RELEASE_NOTES_v0.2.11.md)
- PDFの描画部品（Form XObject）内の文字・図を保持し、解析できない場合は警告と照合画像で確認可能に
- 照合画面に、要確認箇所への拡大と、Markdownの表示／ソース切替を追加
- 大きな画像を含むPDFの変換時のメモリ使用量を削減

### v0.2.10 Public Beta

- [v0.2.10 リリースノート](RELEASE_NOTES_v0.2.10.md)
- 表に重なる図形の実線・破線・点線を区別して出力
- 表の外の見出しによる不要な警告を解消し、塗りと枠を別々に描いた図形の二重表示を修正
- 保存・図の変換・人の確認の要否を分けて表示し、GUIに原本ページとMarkdownを並べる照合画面を追加

### v0.2.9 Public Beta

- [v0.2.9 リリースノート](RELEASE_NOTES_v0.2.9.md)
- PDF工程表の横・縦の両矢印と、先端のセル位置を保持
- 未対応の斜め線を警告と原本照合で確認可能にし、不要な表の警告を削減
- 要確認ページと照合画像の件数を分けて表示し、OCR照合情報の読み順と表示量を改善

### v0.2.8 Public Beta

- [v0.2.8 リリースノート](RELEASE_NOTES_v0.2.8.md)
- PDF工程表の行・列と矢印方向の保持を改善
- 警告付き完了と原本照合用画像、OCRの信頼度・位置表示を追加
- 実験的な復元前チェックと元文書の上書き保護を追加

### v0.2.7 Public Beta

- [v0.2.7 リリースノート](RELEASE_NOTES_v0.2.7.md)
- 工程表の矢印や期間バーを、閲覧用Markdownの表で読み取りやすく改善
- Markdownの文字参照と、実験的な往復編集での本文保持を改善
- PDFの表認識とOCRの文字配置・利用環境の案内を改善

### v0.2.6 Public Beta

- [v0.2.6 リリースノート](RELEASE_NOTES_v0.2.6.md)
- 原文のリンク・画像・参照定義に似た文字列を、表示本文として保持
- 本物のリンク・画像・装飾・生成図を保ち、実験的なHTML表示のエスケープ処理を改善
- 入力と同じ実体を指すハードリンクへのCLI出力を拒否

### v0.2.5 Public Beta

- [v0.2.5 リリースノート](RELEASE_NOTES_v0.2.5.md)
- 入力原本の上書きを防ぎ、スタイル・グループ由来の非表示内容を除外
- Wordの本文・数式・入れ子表、PowerPointのマスター文字と表、Excelの表示形式を改善
- PDFの本文・混在画像・段組みの読み順を保持し、複数表の誤警告を削減
- 原文の記号をMarkdown構文から保護し、実験的な往復編集での本文保持を改善

### v0.2.4 Public Beta

- [v0.2.4 リリースノート](RELEASE_NOTES_v0.2.4.md)
- PDFの表外本文を保持し、二段組の読み順と複数罫線パスの表再構成を改善
- XLSXのシート指定を厳密化し、doctorの終了コードとstrict判定を明確化
- CLIとGUIの図・fallback集計を一致させ、誤警告を削減

### v0.2.3 Public Beta

- [v0.2.3 リリースノート](RELEASE_NOTES_v0.2.3.md)
- 規則的なPDF罫線表をMarkdown表へ変換し、セル文字列の重複を抑制
- 図の小さな隙間やずれへの許容を維持し、未解決の関係は注記として保持
- 大量の図形・診断の出力上限、実際の利用環境を調べるdoctor、PDF OCR連携を追加

### v0.2.2 Public Beta

- [v0.2.2 リリースノート](RELEASE_NOTES_v0.2.2.md)
- PDFの表罫線、矢印方向、分岐ラベルの認識を改善
- XLSXの数式警告と選択シートの出力範囲を改善
- CLI診断を読みやすく集約し、形式別の品質確認を強化

### v0.2.1 Public Beta

- [v0.2.1 リリースノート](RELEASE_NOTES_v0.2.1.md)
- アプリ内の現在バージョン表示、起動時／手動のPublic Betaを含む公開版更新確認、信頼済みリリースページへの導線
- PDF表罫線の抑制と矢印方向保持、診断とXLSX投影の精度改善
- `docredock` launcherとLinux install/uninstallを含む配布導線

### v0.2.0 Public Beta

- [v0.2.0 リリースノート](RELEASE_NOTES_v0.2.0.md)
- [リリース証跡の訂正](RELEASE_EVIDENCE_CORRECTION_v0.2.0.md)
- 視覚接続の推定は安全優先（safe）を既定とし、未解決の関係は fallback と診断に残す
- [v0.1.7 正誤表](ERRATA_v0.1.7.md)

### v0.1.7 Public Beta

- [v0.1.7 リリースノート](RELEASE_NOTES_v0.1.7.md)
- [v0.1.7 正誤表](ERRATA_v0.1.7.md)
- [v0.1.6 正誤表](ERRATA_v0.1.6.md)
- 不確実な図の関係は確定せず、fallback と診断で確認可能にする

## 利用者向け

- [利用ガイド](../docs/ja/user-guide.md)
- [対応機能](../docs/ja/supported-features.md)
- [実験機能](../docs/ja/experimental-features.md)
- [セキュリティとプライバシー](../docs/ja/security-and-privacy.md)

## 保守者向け

- [公開範囲](PUBLICATION_SCOPE.md)
- [リリースチェックリスト](RELEASE_CHECKLIST.md)
- [English publication scope](PUBLICATION_SCOPE.en.md)
- [English release checklist](RELEASE_CHECKLIST.en.md)
