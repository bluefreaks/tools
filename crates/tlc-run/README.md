# tlc-run

JVM と TLC の引数を受け取り、モデルごとに独立した一時ディレクトリで TLC を実行します。

```sh
tlc-run --jar /path/to/tla2tools.jar --tlc-arg=-workers --tlc-arg=2 specs
```

指定ディレクトリ直下の `.tla` を各同名 `.cfg` と並行実行します。

`PATH` に `java` が必要です。全件成功なら 0、モデル・設定・検証のいずれかに失敗すれば 1 を返します。
