# pg-archive-restore

PostgreSQL アーカイブの復元対象を一覧から絞り、復元前後の SQL と合わせて一つのトランザクションで実行します。

```sh
pg-archive-restore prepare --archive snapshot.dump \
  --exclude '^[0-9]+; [0-9]+ [0-9]+ EXTENSION - ' --output restore.list
pg-archive-restore restore --archive snapshot.dump --list restore.list \
  --before-sql 'SET LOCAL lock_timeout = 1000;' --after-sql 'SELECT 1;'
```

PostgreSQL 18 以降の `pg_restore` と `psql` が必要です。離れたサーバーでも短時間で終わるように、表のデータ以外の文をまとめて送り、空の表のデータは送りません。接続先の PostgreSQL URL を `PGDATABASE` に設定します。アーカイブと前後の SQL には、信頼できる入力を使用してください。前後の SQL は同じトランザクション内で実行可能な文にしてください。

`restore` に `--abort-on-stdin-eof` を指定すると、標準入力が閉じたときや読み込みに失敗したときに `pg_restore` を強制終了し、`psql` に `SIGTERM`（猶予後にまだ残っていれば `SIGKILL`）を送って中断し、`COMMIT;` は送りません。既定では無効です。

成功で終了コード 0、復元・入出力エラーで 1、引数エラーで 2 を返します。詳細は `--help` を参照してください。
