# DocRedock v0.4.2 Public Beta

[English](RELEASE_NOTES_v0.4.2.en.md)

配布版のデスクトップアプリ、CLI、MCP サーバーを Rust 版に切り替えました。Windows、macOS、Linux の x64 と ARM64 向けに提供します。

## 変換とレビュー

- `--content-policy complete` を指定すると、対応する非表示内容を出力に含め、確認が必要なことを通知します。
- Word の変更履歴は表示、確定後の内容だけの表示、履歴を含む文書の拒否から選択できます。`sanitized` の出力に削除済みの内容を含める場合は、明示的な指定が必要です。
- Office と PDF の図形は、元の接続情報と位置を使って図表として出力できます。Excel の `--split-sheets` は、シートごとの Markdown、HTML、変換結果をまとめたレビュー用フォルダーを作成します。

署名と公証の状態は、それぞれの配布ファイル内の `SIGNING-STATUS.json` に記載しています。[利用ガイド](../docs/ja/user-guide.md)
