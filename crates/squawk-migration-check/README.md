# squawk-migration-check

Squawk で PostgreSQL の移行 SQL を検査し、実行時の文の分割とトランザクション境界も確認します。SQL は実行しません。

```sh
squawk-migration-check --config .squawk.toml --directory migrations \
  --statement-boundary='-- split here' --autocommit-marker='-- autocommit'
```

ファイルを末尾に指定すると指定分だけを検査します。指定しない場合はディレクトリ直下の `.sql` ファイルを検査します。分割文字列とファイル先頭の自動コミットマーカーは実行側に合わせて指定してください。Squawk の設定には `excluded_rules` 配列が必要です。既定で PATH 上の Squawk を利用します。`--squawk` で変更できます。動作確認は Squawk 2.75.0 で行い、AST 出力形式はバージョン 0.1 を要求します。

検査がすべて通れば 0、診断・入出力エラーは 1、引数の誤りは 2 で終了します。通常の診断は標準出力、実行エラーは標準エラー出力に出ます。
