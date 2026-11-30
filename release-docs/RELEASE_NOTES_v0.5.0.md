# DocRedock v0.5.0 Public Beta

[English](RELEASE_NOTES_v0.5.0.en.md)

DocRedock のデスクトップアプリ、CLI、MCP サーバーが Rust 版になりました。配布済みバイナリの起動に Node.js や .NET の追加インストールは不要です。

## 変換とレビュー

- **Office の図とグラフ**。閲覧用 HTML で、保存済みデータのある Word・PowerPoint のグラフや、PowerPoint でグループ化された図形のラベルを保持する処理を改善しました。Excel・PowerPoint の対応する図では、矢印の方向やラベル、シーケンス図の並び順を反映します。
- **Excel のシート別レビュー**。CLI の `--split-sheets` では、シートごとの Markdown、閲覧用 HTML、変換レポートをまとめて確認できます。
- **PDF の見える内容**。非表示の文字や表示範囲外の文字を判定し、表示中の内容を出力する際に除外する処理を改善しました。PDF はデスクトップでそのまま開けます。CLI では `--allow-pdf`、MCP では `allow_pdf: true` を指定します。
- **共有前の確認**。`--content-policy complete` は対応する非表示内容を含め、共有前の確認が必要なことを通知します。Word で削除された文字を除くには `--revisions final` を指定します。`sanitized` で削除済みの内容も出力する場合は、明示的な許可が必要です。

## 互換性と制約

閲覧用 Markdown と HTML は閲覧・共有向けの出力です。Office への往復編集と新規文書の生成は引き続き実験機能です。グラフは文書に保存されたデータを使用します。正確な配置や値が必要な箇所は原本と照合してください。OCR の利用可否は実行環境によって異なります。

## ダウンロードと更新

[GitHub Releases](https://github.com/Takayuki-Ishimaru/docredock/releases) で OS と CPU に合うファイルを選び、`SHA256SUMS` を照合してから展開してください。更新の際は、先に DocRedock を終了してください。

| OS | CPU | ファイル |
| --- | --- | --- |
| Windows | Intel／AMD 64-bit | `DocRedock-v0.5.0-win-x64.zip` |
| Windows | Arm64 | `DocRedock-v0.5.0-win-arm64.zip` |
| macOS | Intel | `DocRedock-v0.5.0-osx-x64.zip` |
| macOS | Apple Silicon | `DocRedock-v0.5.0-osx-arm64.zip` |
| Linux | Intel／AMD 64-bit | `DocRedock-v0.5.0-linux-x64.tar.gz` |
| Linux | Arm64 | `DocRedock-v0.5.0-linux-arm64.tar.gz` |

起動方法は配布物に同梱する `QUICKSTART.ja.md` に、署名と公証の状況は `SIGNING-STATUS.json` に記載しています。

[利用ガイド](../docs/ja/user-guide.md) · [対応機能](../docs/ja/supported-features.md) · [セキュリティとプライバシー](../docs/ja/security-and-privacy.md)
