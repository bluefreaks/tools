# tlc-run

JVM と TLC の引数を受け取り、モデルごとに独立した一時ディレクトリで TLC を実行します。

```sh
tlc-run --jar /path/to/tla2tools.jar --tlc-arg=-workers --tlc-arg=2 models specs
tlc-run --jar /path/to/tla2tools.jar trace --model specs/Trace.tla --config specs/Trace.cfg --trace-file trace.ndjson -- generate-trace '{trace}'
```

`models` は指定ディレクトリ直下の `.tla` を各同名 `.cfg` と並行実行します。`trace` は生成コマンドの `{trace}` 引数に一時ファイルの絶対パスを渡し、TLC をそのファイルと同じディレクトリで起動します。設定からは同ファイルを相対パスで参照できます。

`PATH` に `java` が必要です。全件成功なら 0、モデル・設定・生成・検証のいずれかに失敗すれば 1 を返します。
