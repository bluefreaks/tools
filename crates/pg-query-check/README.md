# pg-query-check

PostgreSQL が準備した SQL の結果列を、呼び出し元から受け取った行型と照合します。

```sh
pg-query-check --schema example --camel-case < queries.json > report.json
```

接続先は既定で環境変数 `PG_QUERY_CHECK_DATABASE_URL` に指定します。`--database-env` で変数名を変更できます。接続先はローカルの PostgreSQL 18 か Unix ソケットです。検査するスキーマは `--schema` で指定します。クエリの実行は行わず、列と型の取得に PostgreSQL の準備済みステートメントを使います。

入力 JSON の例です。

```json
{
  "queries": [
    {
      "file": "items.ts",
      "line": 1,
      "sql": "select 1 as item_count",
      "kind": "rows",
      "enumSpecs": {},
      "rowFields": {
        "itemCount": {
          "allowsNull": false,
          "arrayElement": null,
          "closedStringLiterals": null,
          "display": "number",
          "kind": "number"
        }
      }
    }
  ],
  "typeRules": {}
}
```

`rowFields` は結果列名ごとの型情報です。`--camel-case` を指定すると、照合時に SQL の列名を camelCase に変換します。`kind` が `exec` のクエリは `rowFields` を `null` にできます。`enumSpecs` は列名に対する `{"kind":"key","key":"table.column"}` または `{"kind":"inline","values":["one","two"]}` です。`typeRules` は PostgreSQL 型名から `{"kind":"期待する型","code":"診断コード","reason":"説明"}` への対応です。

標準出力に `diagnostics`、`referencedEnums`、`describeMs`、`analyzeMs` を含む JSON を出力します。終了コード 0 は診断なし、1 は診断あり、入力や接続に失敗した場合は報告なしで非 0 になります。引数の不備は終了コード 2 です。NULL の可能性はカタログと SQL 構文から推定します。関数本体の動作や実行結果は検査対象外です。ソースからビルドする場合は C コンパイラと libclang が必要です。
