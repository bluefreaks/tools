# postgres-worktree

ローカルの Compose サービスで PostgreSQL を起動し、テンプレートから作業用データベースを用意します。指定順に入力ファイルの内容を連結し、その SHA-256 の先頭 12 桁で同じ仕様のサービスを共有します。

```sh
postgres-worktree --spec Containerfile --spec compose.yaml \
  --compose compose.yaml --service postgres --container-prefix dev-pg- \
  --image-prefix dev-pg: --spec-label dev.pg.spec \
  --spec-variable PG_SPEC --port-variable PG_PORT --port 25432 \
  --cache /tmp/example-cache --database sandbox --template template0 \
  --owner postgres --login postgres
```

Compose 側でコンテナ名、イメージ、仕様ラベル、ループバックの公開ポート、ヘルスチェックを設定します。`--registry` でビルドの前に試すイメージの取得先を指定できます。`--print-container` と `--print-port` は起動せずに値を表示します。キャッシュは起動識別子と公開ポートを記録します。

作成したデータベースには、Compose ファイルのあるディレクトリをコメントで記録します。新しいデータベースを作るとき、記録したディレクトリがなくなったものを削除します。接続中のものと、この記録がないものは残します。

Docker と Compose、イメージ内の PostgreSQL 18 以降、`psql`、`timeout` が必要です。データベース識別子には小文字の ASCII 英数字とアンダースコアを使用し、63 バイト以下とします。成功は終了コード 0、入力や状態の誤りは 1、引数の誤りは 2 です。外部コマンドの終了コードを引き継ぎ、時間切れは 124 を返します。
