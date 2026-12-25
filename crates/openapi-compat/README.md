# openapi-compat

既存クライアントの OpenAPI JSON と候補サーバーの OpenAPI JSON を比較する。リクエストは既存クライアントが送る値を候補サーバーが受け入れるか、レスポンスは候補サーバーが返す値を既存クライアントが読めるかを判定する。

```sh
openapi-compat batch < comparisons.json
```

`batch` は標準入力から `{"server": {...}, "clients": [{"contract": {...}}]}` を読み、クライアントと同じ順で `{"findings":[...]}` または `{"error":"..."}` を返す。各 `findings` は `operation` と `verdict` を持つ。各クライアントに `decoder` と `idsExtension` を指定できる。`idsExtension` は、クライアント文書内のトップレベル拡張に記された `operationId` 一覧を使う。`decoder` の `excludedTags` は検査対象外のタグ、`responseFilters` はクライアントが送るフィルター値を指定する。

`profile` で、呼び出し側が扱うエラー応答（`problem`）と、必須クエリーに応じて絞り込むレスポンスの宣言（`projections`）を指定できる。`problem` は `mediaType`、`baseSchema`、`codeField`、`statusField`、およびステータス別の `handlers`（`codes` と任意の `fields`）を受け取る。各 `projections` は、対象 `operations`、候補文書の `extension`、必須 `parameter`、値の取得元 `input`、レスポンスの `root` コンポーネントと絞り込み先 `targets` を指定する。

終了コードは、全処理が互換なら `0`、不適合、未証明、またはバッチ内で読み取れないクライアントがあれば `1`、引数や読み取り、サーバー文書にエラーがあれば `2`。ローカル参照で表現できる JSON 契約を対象とし、証明できないスキーマ構文や複数のメディア型は未証明として返す。
