# migration-order-check

Git の基準コミットと SQL マイグレーションを比較します。

```sh
migration-order-check --directory db/changes origin/main HEAD
migration-order-check --directory db/changes --staged HEAD
migration-order-check --directory db/changes --working-tree HEAD
```

番号が重複する場合や、過去のファイルに変更がある場合はエラーにします。Git 履歴から既存の重複に対する番号修正を確認します。ベースラインによる置換には `--baseline-source-prefix` と `--baseline-proof` が必要です。検証プログラムを `SOURCE_COMMIT --verify BASELINE_FILE` で呼び出します。既定の制限時間は 180 秒です。

検証成功は終了コード 0、違反や Git・検証プログラムの失敗は 1、引数の誤りは 2 です。Git と UTF-8 のファイル名が必要です。
