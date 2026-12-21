# BLUE FREAKS tools

BLUE FREAKS の開発と運用に使うツールです。対応する機能と環境は BLUE FREAKS の必要に応じて決めます。外部向けの互換性維持や個別サポートは約束しません。

## arb-check

Android の `locale-config` で指定した言語ごとに、Flutter の ARB ファイルと翻訳キーの不足を調べます。翻訳文の内容は判定しません。

```sh
cargo run --locked -p arb-check -- --locales examples/locales.xml examples/l10n.yaml
```

この例では何も出力せずに終了します。`examples/messages/labels_en.arb` から `greeting` を削除すると、ファイル名と不足したキーを標準エラーに出力します。

`--locales` に XML ファイルを指定します。残りの引数には Flutter の設定ファイルを複数指定できます。パターンは `'packages/*/l10n.yaml'` のように引用符で囲みます。

各設定ファイルの `arb-dir` と `template-arb-file` が翻訳の場所と基準を決めます。必須言語のほか、同じ接頭辞で存在する追加の言語も検査します。`@` で始まるメタデータは比較から除きます。

| 終了コード | 結果 |
| --- | --- |
| 0 | すべての翻訳キーが揃っている |
| 1 | 必須の ARB ファイルまたは翻訳キーが不足している |
| 2 | 引数や入力に不備がある、または設定ファイルが一つも見つからない |

## aab-check

Android App Bundle に含まれる `arm64-v8a` と `x86_64` の共有ライブラリを読み、16 KiB ページで使うための ELF セグメントの配置を検査します。APK の ZIP アラインメントや実機での動作は別途確認してください。

```sh
aab-check application.aab
```

成功時はライブラリごとに LOAD の最小アラインメントと GNU_RELRO の判定を出力します。対象ライブラリがない場合、同じパスが重複する場合、アーカイブやライブラリに不備がある場合は失敗します。

## 配布

ルートの `Cargo.toml` でワークスペースのバージョンを上げると、`main` の検証後に GitHub Actions が Linux と macOS の ARM64 版と x86_64 版を [Releases](https://github.com/bluefreaks/tools/releases) に公開します。公開した版は変更できません。修正は次の版で配布します。

自作部分には [MIT License](LICENSE) を適用します。配布物には依存ライブラリのライセンスを `THIRD_PARTY.txt` にまとめて同梱します。
