# DocRedock Rust パッケージ・クイックスタート

このパッケージには Rust 製の CLI、MCP サーバー、デスクトップアプリが入っています。 [English](QUICKSTART.en.md)

コマンドは展開先で実行します。Windows PowerShell では `./docredock` の代わりに `.\docredock.cmd` を使います。バージョンは `./docredock --version` で確認できます。

## 起動

- Windows では `DocRedock.exe` を開き、CLI は `docredock.cmd` を使います。
- macOS では `DocRedock.app` を開き、CLI は `./docredock` を使います。
- Linux では展開先の `./DocRedock` を開き、CLI は `./docredock` を使います。ユーザー領域への導入は `./install.sh`、削除は `./uninstall.sh` です。既定の導入先は `$HOME/.local` です。

## 書き出し

CLIは既定でReadable Markdownを出力するため、`--profile readable`は省略できます。

```sh
./docredock export input.xlsx --content-policy visible --output input.md
./docredock export report.xlsx --format html --content-policy visible
./docredock export input.docx --ai-package zip --output-dir output
```

AI向けパッケージには、Markdown、原文の位置情報を持つ分割本文、レビュー結果、検証用ハッシュを含むマニフェストが入ります。フォルダー形式と ZIP 形式を同梱の Python リーダーで読めます。 [Python リーダー](docs/examples/ai_package_reader.py) · [AI パッケージ形式](docs/reference/ai-package.md)

## PDF入力

CLI で PDF を変換するには `--allow-pdf` を指定します。デスクトップは既定で PDF を受け付けます。

```sh
./docredock export report.pdf --allow-pdf --output-dir output
```

## AIツールで使う（MCP）

`./docredock mcp` で MCP サーバーを起動します。Claude Code・GitHub Copilot・Codex への登録は、デスクトップの「AI連携」または `./docredock agents install` から行えます。登録後は AI ツールを再起動してください。CLI で解除する場合は `./docredock agents uninstall` を使います。

## ソースからビルド

CLIのビルドにはRust 1.92以降、デスクトップにはRust 1.95以降が必要です。RustのネイティブツールチェーンとPythonを導入したうえで、次のコマンドでこの配布パッケージを作成します。

```sh
sh tools/publish-rust.sh NEW_OUTPUT_DIRECTORY
```

## 公開版の参考資料

- [利用ガイド](docs/ja/user-guide.md)
- [対応機能](docs/ja/supported-features.md)
- [形式別対応範囲](docs/FORMAT_CAPABILITY_MATRIX.md)
- [変更履歴の既定値](docs/reference/revision-defaults.md)
- [セキュリティとプライバシー](docs/ja/security-and-privacy.md)
- このパッケージの版に対応する日英のリリースノートは `release-docs/` にあります。
