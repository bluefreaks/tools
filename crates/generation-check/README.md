# generation-check

mise タスクを実行し、対象タスクが宣言した生成物を更新する必要があるか確認します。

```sh
generation-check --tag verify-fixtures --task-prefix generate: --clean-on-ci
```

対象タスクの `outputs` には Git の glob パス指定で扱えるパターンを指定してください。生成前後に Git の変更状態と作業ツリーにあるファイルの内容を比較します。`--clean-on-ci` を指定し、`CI` が `true` または `1` の場合は、実行後に生成対象の差分がないことも確認します。macOS と Linux 向けです。

終了コードは成功時に `0`、生成物に更新が必要な場合や確認の失敗時に `1`、引数の不備に `2` です。
