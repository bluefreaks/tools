# release-artifact

インストール済みの Node パッケージから配備用の依存アーカイブを作り、成果物のファイル一覧と SHA-256 を記録します。

```sh
release-artifact pack-node --package node_modules/example --output bundle/tool.tar.gz
release-artifact seal --directory bundle
(cd bundle && sha256sum -c SHA256SUMS)
```

`pack-node` はシンボリックリンクを解決し、各パッケージの実体と同階層にある本番依存をたどります。`--exclude REGEX` で除外対象を指定できます。必要な依存が欠ける場合や同名パッケージの実体が複数ある場合は失敗します。実行には `cp` と `tar` が必要です。

`seal` は固定の成果物ディレクトリを対象に、相対パス順の `SHA256SUMS` を書き、そのファイルの SHA-256 を標準出力へ返します。UTF-8 の通常ファイルが対象で、空の成果物やシンボリックリンクは受け付けません。終了コードは成功 0、入出力・処理エラー 1、引数エラー 2 です。
