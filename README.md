# BLUE FREAKS tools

BLUE FREAKS の開発・運用で使うコマンドラインツール集です。

| 目的 | コマンドと使い方 |
| --- | --- |
| Flutter の翻訳ファイルや翻訳キーの不足を見つける | [`arb-check`](crates/arb-check/README.md) |
| Android App Bundle 内の共有ライブラリが 16 KiB ページの配置要件を満たすか調べる | [`aab-check`](crates/aab-check/README.md) |

[GitHub Releases](https://github.com/bluefreaks/tools/releases) から、OS (Linux / macOS) と CPU (ARM64 / x86_64) に合う `tools-*.tar.gz` をダウンロードして展開します。使うコマンドを `PATH` の通ったディレクトリに置き、`arb-check --help` のように引数を確認できます。

対応範囲は BLUE FREAKS の必要に応じて決めます。外部向けの互換性維持や個別サポートは保証しません。

[MIT License](LICENSE) · 依存ライブラリのライセンスは配布物の `THIRD_PARTY.txt` に収録しています。
