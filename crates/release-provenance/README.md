# release-provenance

Git タグの到達可能コミット数を数え、呼び出し元が用意した変更根拠を配備先ごとに集約します。

```sh
release-provenance count-tags --root . --prefix sample-v
release-provenance reduce < evidence.json
```

`count-tags` は Git を使い、タグ名と件数のペアの配列を返します。`reduce` は `revisions`、処理順を示す `order`、検証済みの `verified`、対象の `destinations` を受け取ります。各変更には `revision`、`hidden`、`review_required`、`undoes`、`claims` と `revert` が必須です。リンクには `item`（`category` と `id`）、`revision`、`destinations`、`sources`、`hidden` を指定します。呼び出し元が外部の根拠、採用するカテゴリ、配備先と順序を決めます。

標準出力に JSON を返します。終了コードは成功 0、欠損・循環・Git エラーなどの処理失敗 1、引数エラー 2 です。
