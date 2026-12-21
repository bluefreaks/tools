# pr-outcome-record

閉じた、またはマージ済みの GitHub プルリクエストを、Markdown ファイルに追記します。GitHub CLI (`gh`) の認証で対象の PR を読み取ります。

```sh
pr-outcome-record --output decisions.md --link-dir proposals \
  https://github.com/example/project/pull/42 example
```

この例では、追記先と同じ場所に `proposals/example.md` が必要です。リンクの各パス要素には文字、数字、`_`、`-`、`.` を使えます。`.` と `..` は使えません。

追記先の親ディレクトリは Linux または macOS の書き込み可能なローカルファイルシステムに置きます。追記先がなければ新規作成します。既存ファイルは UTF-8 の通常ファイルが必要です。中断時に残った `.<ファイル名>.pr-outcome.pending` は次の追記時に回収します。

終了コードは追記成功と同一イベントの再実行が `0`、入力ファイル・PR の状態・取得・更新のエラーが `1`、引数の書式エラーが `2` です。
