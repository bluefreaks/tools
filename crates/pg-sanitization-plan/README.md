# pg-sanitization-plan

PostgreSQL の匿名化ポリシーと SQL テンプレートから処理・検証用 SQL を生成し、カタログへの適用範囲を監査します。

```sh
pg-sanitization-plan --policy policy.json \
  --sanitize-template sanitize.template.sql --verify-template verify.template.sql \
  --sanitize-output sanitize.sql --verify-output verify.sql generate
pg-sanitization-plan --policy policy.json \
  --sanitize-template sanitize.template.sql --verify-template verify.template.sql \
  --sanitize-output sanitize.sql --verify-output verify.sql audit < catalog.json
```

ポリシーは JSON で、テーブルごとに維持、消去、列単位の変換を指定します。テンプレートには `@@OPERATIONS@@` か、検証対象を埋め込む `@@CATALOG_TABLES@@`、`@@SANITIZE_TABLES@@`、`@@CLASSIFIED_COLS@@`、`@@TRUNCATE_TABLES@@` を一度ずつ指定します。SQL テンプレートと式は、信頼できる入力だけを使用してください。監査入力は、列、外部キー、制約を含む PostgreSQL カタログの JSON スナップショットです。

生成または監査成功で終了コード 0、違反または入出力エラーで 1、引数エラーで 2 を返します。監査結果は JSON 配列です。詳細は `--help` を参照してください。
