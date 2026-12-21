# process-guard

Unix で開発コマンドの実行時間、プロセス分離、ローカルポートの割り当てを管理します。

```sh
process-guard run 15 -- ./example-command
bash -c 'process-guard session -- ./example-command & wait'
exec 9>>./port.lock
process-guard lease 9 5500 5501
process-guard age ./port.lock
exec 9>&-
```

- `run` は子プロセスグループを作ります。時間切れのときは TERM、3 秒後も実行中なら KILL を送ります。コマンドの終了値を引き継ぎ、時間切れは `124` を返します。
- `session` は新しい Unix セッションを作成して同じ PID でコマンドを実行します。ジョブ制御でプロセスグループのリーダーにした場合は失敗します。
- `lease` は継承したファイル記述子のロックを取得し、指定したポートが `127.0.0.1` にバインドできるか確認します。ロックの寿命は呼び出し元のファイル記述子が決めます。ポートを確保し続ける機能ではありません。同じロックを使う呼び出し元が割り当てを調整できます。
- `age` はパスの最終更新から経過した秒数を返します。

ツールの処理エラーは `1`、引数エラーは `2` です。
