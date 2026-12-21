# event-contract-codegen

型付きイベントの Dart ソース、ウェアハウス列の YAML、GA4 カスタムディメンションの JSON、ウェアハウステーブルの TypeScript 定義を生成します。

- 共通引数の `--catalog` は `parameters.json`、`types.json` と領域ごとの JSON を置いたディレクトリです。`--policy` で検査の上限と生成対象の Dart 型を指定します。
- `generate` は `--base-ref` と `--base-catalog` で指定した Git 上の契約と照合します。列定義は YAML の `tables` 配列から読みます。対応する BigQuery 列型は BOOL、DATE、INT64、STRING、TIMESTAMP です。生成先と Dart フォーマッターは引数で指定します。
- `check-callers --pathspec ...` は選択した Git ソースファイルに現役イベント型の参照があるか検査します。

`event-contract-codegen --help` と各サブコマンドの `--help` で全引数を確認できます。成功は終了コード 0、入力・契約・整形・出力エラーは 1、引数エラーは 2 です。
