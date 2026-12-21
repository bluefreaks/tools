# BLUE FREAKS tools

BLUE FREAKS の開発・運用で使うコマンドラインツール集です。

| 目的 | コマンド |
| --- | --- |
| Flutter の翻訳ファイルやキーの不足を見つける | [`arb-check`](crates/arb-check/README.md) |
| Android App Bundle の 16 KiB ページ向け ELF 配置を検査する | [`aab-check`](crates/aab-check/README.md) |

[Releases](https://github.com/bluefreaks/tools/releases) から OS (Linux / macOS) と CPU (ARM64 / x86_64) に合う `tools-*.tar.gz` をダウンロードして展開します。使うコマンドを `PATH` の通った場所に置き、引数は `--help` で確認します。

対応範囲は BLUE FREAKS の必要に応じて決めます。外部向けの互換性維持や個別サポートは保証しません。

[MIT License](LICENSE) · 依存ライブラリのライセンスは配布物の `THIRD_PARTY.txt` に収録しています。
