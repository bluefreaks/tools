# dart-snapshot-run

Dart SDK のバージョンと指定したソースをもとに AOT スナップショットを再利用します。同じキーを複数のプロセスが作成した場合も、完成したファイルだけを公開します。

```sh
dart-snapshot-run --sdk /opt/dart-sdk --entrypoint bin/check.dart \
  --packages .dart_tool/package_config.json --cache .dart_tool/aot \
  --name check --source-dir bin --source-dir lib --key-file pubspec.lock -- --help
```

キーには `--source-dir` 内の Dart ソースと、順番どおりに渡した `--key-file` が入ります。呼び出し元は、依存のロックファイルなどコンパイル結果に影響するファイルを指定してください。`--no-build` はキャッシュがなければ Dart ソースを実行します。`--export-key` でキャッシュのキーを実行先の環境変数に渡せます。

コンパイルまたは実行したツールの終了コードを引き継ぎます。入出力や起動の失敗は 1、引数の誤りは 2 です。Linux と macOS に対応します。
