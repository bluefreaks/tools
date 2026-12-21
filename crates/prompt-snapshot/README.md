# prompt-snapshot

プロンプトのフィクスチャからレビュー用 Markdown を生成する。

```sh
prompt-snapshot --generated-by 'generate:prompts' < prompts.json > snapshots.json
```

標準入力は `id`、`reach`、`provider`、`sourceName`、`fixtures` を持つオブジェクトの JSON 配列。フィクスチャは `name`、`revision`、任意の `reference`、JSON を文字列にした `request`、文字列配列の `textSections`、`{label, format: "text" | "json", value}` の配列 `slots` を受け取る。標準出力は入力順の Markdown 文字列の JSON 配列。呼び出し元が入力を展開し、識別子を算出し、出力先を決める。

終了コードは成功時に 0、入力や出力のエラーで 1、引数エラーで 2。
