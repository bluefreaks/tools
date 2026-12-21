# log-evidence

ログやテスト結果から機密値を除いて、検証用の証跡を保存します。呼び出し元が入力、出力先、機密値の環境変数名を決めます。

```sh
log-evidence publish --secret-env 'DEMO_SECRET=[REDACTED]' ./staging ./reports
log-evidence record --secret-env 'DEMO_SECRET=[REDACTED]' ./session.log ./ready -- ./example-command
log-evidence exceptions --mark ./session.log ./cursor
log-evidence exceptions ./session.log ./cursor
```

- `publish` は処理が完了したディレクトリを `run-*/evidence` に公開して、そのパスを標準出力に表示します。入力は書き込みが完了したディレクトリに限定します。シンボリックリンク、特殊ファイル、機密値を含む名前やバイナリを検出すると公開を中止します。
- `record` は子プロセスの標準出力と標準エラーをまとめて記録し、起動後に準備完了ファイルを作ります。どちらの出力先も既存ファイルには上書きしません。INT と TERM を受けると子プロセスグループを停止して残りの出力を処理します。
- `--discover-pattern` は第 1 キャプチャで UTF-8 の値を抽出します。パターンは最大 256 バイトの範囲で照合できる形にしてください。`--discover-replacement` は置換文字列です。`--probe` と `--probe-arg=値` で事前に値を抽出できます。プローブは既定で 15 秒、標準出力は最大 16 MiB です。平文、JSON、XML、URL エンコードの表現を置換します。画像内の文字や圧縮データの内容は検査対象外です。
- `exceptions` は Android の時刻付き logcat から Flutter、Dart、Android Runtime、libc のエラーを集計します。`--mark` で現在の行を記録し、表示時に記録位置から差分を読みます。キャプチャの稼働状態は呼び出し元が `--capture-running` で指定します。

Unix 環境が対象です。終了コードは成功が `0`、処理エラーが `1`、引数エラーが `2` です。`record` は子プロセスが先に終了した場合にその終了コードを返します。
