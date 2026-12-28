# process-guard

Unix で開発コマンドの実行時間とプロセスの分離を管理します。

```sh
process-guard run 15 -- ./example-command
bash -c 'process-guard session -- ./example-command & wait'
```

- `run` は子プロセスグループを作ります。時間切れのときは TERM、3 秒後も実行中なら KILL を送ります。コマンドの終了値を引き継ぎ、時間切れは `124` を返します。
- `session` は新しい Unix セッションを作成して同じ PID でコマンドを実行します。ジョブ制御でプロセスグループのリーダーにした場合は失敗します。

ツールの処理エラーは `1`、引数エラーは `2` です。
