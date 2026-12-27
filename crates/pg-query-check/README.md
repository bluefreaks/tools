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
      "rowVariants": [
        {
          "itemCount": {
            "allowsNull": false,
            "arrayElement": null,
            "closedLiterals": null,
            "display": "number",
            "kind": "number"
          }
        }
      ]
    }
  ],
  "typeRules": {}
}
```

`rowVariants` は行型の union の要素を並べた配列で、各要素は結果列名ごとの型情報です。union でない行型は要素が1つです。列は、どれか1つの要素にあれば足ります。`--camel-case` を指定すると、照合時に SQL の列名を camelCase に変換します。`kind` が `exec` のクエリは `rowVariants` を `null` にできます。`enumSpecs` は列名に対する `{"kind":"key","key":"table.column"}` または `{"kind":"inline","values":["one","two"]}` です。`typeRules` は PostgreSQL 型名から `{"kind":"期待する型","code":"診断コード","reason":"説明"}` への対応です。

標準出力に `diagnostics`、`referencedEnums`、`describeMs`、`analyzeMs` を含む JSON を出力します。終了コード 0 は診断なし、1 は診断あり、入力や接続に失敗した場合は報告なしで非 0 になります。引数の不備は終了コード 2 です。関数本体の動作や実行結果は検査対象外です。

## NULL の判定

NOT NULL、検証済みの CHECK 制約、`WHERE`、`ON`、`SET`、`VALUES` を合わせて、返りうる行を求めます。

- `UNCOVERED_ROW`: どの要素にも当てはまらない行が返りうる。
- `NULLABILITY_MISMATCH`: 要素が1つの行型で、NULL を許さない列が NULL になりうる。
- `STATE_DECIDES_NULL`: NULL を許す列の値の有無が、CHECK 制約とほかの列の値から決まる。状態ごとに要素を分けて宣言する。

大小の比較や関数の結果は「分からない」として扱い、探索が長くなったときは打ち切ります。どちらの場合も、誤った行型を通すことはなく、正しい行型を退けるか、`STATE_DECIDES_NULL` を見落とすことがあります。ビュー、`BEGIN ATOMIC` で書いた SQL 関数、`*`、行全体を入れた列は、元の表の制約までたどります。ほかの言語の関数が返す列どうしの関係と、書き込み前に値を変えるトリガーは見ません。

2つの列がそろって初めて決まる事実は、要素の組み合わせをすべて書かせることになるため、`STATE_DECIDES_NULL` にしません。

ソースからビルドする場合は C コンパイラと libclang が必要です。
