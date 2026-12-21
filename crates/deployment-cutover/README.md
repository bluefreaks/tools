# deployment-cutover

呼び出し元のフックを実行して、移行と配備を順序付ける。

```sh
deployment-cutover --fenced --drain-timeout-ms 60000 --poll-ms 1000 --stable-checks 3 -- ./deployment-hook
```

コマンドの末尾にフェーズ名を渡す。入場制限なしでは `preflight`、`migrate`、`deploy` を順に実行する。制限ありでは `preflight`、`hold`、`probe`、`fence`、`migrate`、`unfence`、`release` の順になる。

`probe` には残り時間のミリ秒も渡す。標準出力は稼働中の処理数を示す 0 以上の整数一つ。指定回数連続して 0 になるまで待機する。`hold` から `fence` の間で失敗した場合は `release` を試みる。`migrate` 開始後に失敗した状態の復旧は呼び出し元が管理する。

配備の排他制御、制限の実装、移行記録、再実行方針は呼び出し元が管理する。プローブ以外のフックのタイムアウトは呼び出し側で設定する。終了コードは 0 が成功、1 がフック失敗またはタイムアウト、2 が引数の書式エラー。
