# paged-record-lookup

二段階のページ付き JSON API を読み取り、指定した識別子に一致するレコードを新しい順に出力します。

```sh
paged-record-lookup --config lookup.json -- --help
paged-record-lookup --config lookup.json -- <設定で定義した引数>
```

呼び出し側の JSON 設定で対象の選び方、HTTPS エンドポイント、クエリ項目、認証コマンド、読み取り上限、照合位置、出力項目を指定します。アクセストークンは設定した引数、環境変数、認証コマンドの順に取得し、curl の標準入力でヘッダーとして渡します。PATH 上の curl が必要です。

- `parents` は親レコードの一覧、`records` は親ごとのレコード一覧です。`records` と `token` はレスポンス内の JSON Pointer です。親のキーが重複した場合は最後の値を使います。
- `match_paths` は大文字小文字を区別せず先に指定した位置から UUID を照合します。`timestamp_path` の日時で結果を並べ替えます。
- `shapes` はフィールド順に並べたオブジェクトを定義します。型は `string`、`boolean`、`object`、`string-map`、`category`、または名前付きの形です。`[]` は配列、`?` は省略可能なフィールドです。
- `fields` は出力名と `parent` または `record` の JSON Pointer を指定します。欠落時は `default` を使います。配列は `any_true` で指定したいずれかの位置が `true` の要素に絞れます。
- 上限ページに次のページがある場合は `scanTruncated` が `true` になります。検索時間を狭めると確認範囲を絞れます。

成功時は標準出力に JSON を 1 行出力して終了コード 0 を返します。設定、引数、認証、通信、またはレスポンスが不正な場合は標準エラーに診断を出し、終了コード 1 を返します。CLI 自体の引数の使い方に誤りがある場合は終了コード 2 を返します。
