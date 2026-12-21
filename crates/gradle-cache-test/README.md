# gradle-cache-test

Gradle の依存キャッシュを読み取り専用で共有し、作業ディレクトリごとに Gradle のコマンドを実行します。

```sh
gradle-cache-test --cache "$cache_dir" --user-home "$gradle_home" \
  --work-dir . --key-root . --key-input gradle/libs.versions.toml \
  --keep 3 --wait-seconds 480 -- ./gradlew --no-daemon test
```

キャッシュを初期化する実行で Gradle が `caches/modules-2` を作る必要があります。依存関係や Gradle の動作に影響する入力は、呼び出し元で `--key-input` に指定してください。ローカルファイルシステムを使う macOS と Linux に対応します。

終了コードは成功時に `0`、Gradle の失敗時はその終了コード、キャッシュや起動の失敗時に `1` です。引数の不備は `2` です。
