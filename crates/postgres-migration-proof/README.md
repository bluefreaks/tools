# postgres-migration-proof

PostgreSQL のマイグレーション履歴を検証します。アプリケーションのランタイムが既存の台帳に従って SQL を適用し、この CLI が一時データベースでの再生順序と比較を制御します。

```sh
postgres-migration-proof --runtime ./fixture-runtime --template fixture_template \
  seeded --database-prefix fixture --seed-file seed.sql \
  --catalog-query catalog.sql --routine-setup check-setup.sql --routine-query check.sql

postgres-migration-proof --runtime ./fixture-runtime --template fixture_template \
  compact --native --exclude-table public.fixture_ledger \
  '--statement-breakpoint=-- statement-breakpoint' HEAD \
  --through 40 --output ./proof
```

- `seeded` は全チェックポイントを累積再生し、既定では末尾 5 件から個別に再生します。`--window` で件数、`--full` で全件、`--concurrency` で並列数を指定できます。`--plpgsql-only` はルーチン検査のみ実行します。各シード断片の先頭は `-- seed-after: NNNN` です。同じ番号の断片は記載順に適用します。
- `compact` は元の履歴を再生し、スキーマ、データ、シーケンス値、拡張機能を比較します。`--through` と `--output` は新しいベースラインと比較資料を出力します。`--verify NNNN_baseline.sql` は既存のベースラインを検証します。記録された二分以内の再生時間内に限り、生成された UUID v7 と時刻を正規化します。
- 圧縮には Git、tar、diff、Squawk と PostgreSQL 18 以降のクライアントが必要です。`--docker-context` は指定リビジョンの Dockerfile からループバック専用の一時コンテナを起動します。`--native` は呼び出し元が用意した UTC の PostgreSQL を使用します。ループバックの `PGHOST` と `PGPORT` を明示し、ランタイムに同じ接続先を設定してください。
- 終了値は成功が 0、証明の不一致・入力・処理エラーが 1、引数の誤りが 2 です。SIGINT と SIGTERM の終了値はそれぞれ 130 と 143 です。失敗したコンパクションの差分は、生成時に指定した出力ディレクトリへ記録します。

## ランタイムの接続

`--runtime-arg` を必要な順序で繰り返します。ランタイムは標準入力から 1 行 1 リクエストの JSON を読み、標準出力に同じ `id` の `value` または `error` を 1 行で返します。ログは標準エラーへ出力します。複数の要求が並行する場合があります。EOF を受け取ったら、ランタイムが一時データベースと接続を解放します。

| 操作 | `args` | 結果 |
| --- | --- | --- |
| `catalog`, `expand` | `null` | 現行または復元した履歴の配列 |
| `historical-prefix` | `source`, `scratch`, `boundary` | ベースラインの `header` と `migrations` |
| `clone` / `drop` | `database` とクローン元の `template` / `database` | `null` |
| `reap` | `null` | `null` |
| `apply`, `reconcile` | `database`, `migrations` | 適用した番号と名前の組の配列 |
| `seed` | `database`, `sql` | トランザクション単位で適用、`null` |
| `query` | `database`, `query` と任意の `setup` ファイルパス | カタログは `line` 文字列を持つ行の配列、ルーチン検査は所見の配列 |

履歴の各要素は `id`、`name`、SQL ファイルの `path` を持ちます。カタログの順序と追記済み台帳の検証はランタイムが担当します。コンテナを使用する場合、CLI がランタイムに一時接続先を `TEST_ADMIN_DATABASE_URL` で渡します。
