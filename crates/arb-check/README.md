# arb-check

Flutter の ARB ファイルと翻訳キーの不足を調べます。`examples/` があるディレクトリで次の例を実行できます。

```sh
arb-check --locales examples/locales.xml examples/l10n.yaml
```

## 検査範囲

必須言語は `--locales` に渡す [Android の `locale-config` XML](../../examples/locales.xml) で指定します。[Flutter の設定ファイル](../../examples/l10n.yaml) は複数指定できます。パターンは `'packages/*/l10n.yaml'` のように引用符で囲みます。

設定ファイルが 1 件でも見つかると、一致しないパターンがあっても検査を続けます。全パッケージが検査対象に含まれるかは別途確認してください。

各設定の `arb-dir` 内で、必須言語に加えて `template-arb-file` と同じ接頭辞の ARB も検査します。上の例では [`labels_ja.arb`](../../examples/messages/labels_ja.arb) を基準に、必須の [`labels_en.arb`](../../examples/messages/labels_en.arb) と他の `labels_*.arb` を照合します。

親言語から継承できるキーも各ファイルに必要です。`@` で始まるメタデータと翻訳文の内容は検査しません。

## 終了コード

| コード | 結果 |
| --- | --- |
| 0 | 検査対象に不足なし。出力なし |
| 1 | 必須の ARB ファイルまたは翻訳キーが不足 |
| 2 | 引数や入力が不正、テンプレートを読み込めない、または一致する設定が 0 件 |

不足やエラーは標準エラー出力に表示します。不足と入力エラーが重なる場合は `2` を返します。
