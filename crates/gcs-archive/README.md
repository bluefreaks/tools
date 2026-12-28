# gcs-archive

Cloud Storage に上書きできないアーカイブを保存し、世代とチェックサムを確かめながら標準出力へ流します。復号前のファイルをディスクに置かずに、次のコマンドへ渡せます。

```sh
gcs-archive create example-bucket daily/20260102T030405Z.bin ./archive.bin
gcs-archive read-latest example-bucket --prefix daily/ --pattern '([0-9]{8}T[0-9]{6}Z)\.bin' \
  --max-age-hours 36 --selection ./selected >archive.bin
gcs-archive read example-bucket daily/20260102T030405Z.bin --generation 1234567890 --selection ./selected >archive.bin
gcs-archive list example-bucket --prefix ids/ --pattern '([0-9]+)'
```

- `create` は同じ名前のオブジェクトがあると失敗します。
- `read` は指定した世代だけを読みます。`read-latest` は名前の UTC 時刻 (`YYYYMMDDTHHMMSSZ`) が最も新しいものを選びます。時刻が 5 分より先のものは選ばず、`--max-age-hours` より古ければ失敗します。
- どちらも CRC32C が一致したときだけ、`--selection` のファイルに `名前#世代` を書きます。一致しないデータも標準出力には流れるため、受け取る側は終了コードを確かめてから使ってください。
- `list` は名前から取り出した値を1行ずつ出力します。形の違う名前が1つでもあれば、何も出力せずに失敗します。
- `--pattern` は `--prefix` より後ろの全体に一致させる正規表現で、最初のグループが取り出す値です。

認証には [Application Default Credentials](https://cloud.google.com/docs/authentication/application-default-credentials) を使います。一時的な失敗は SDK の既定に従って最長 5 分再試行します。エミュレーターは `STORAGE_EMULATOR_HOST` と `STORAGE_EMULATOR_HOST_GRPC` で指定します。

成功は `0`、処理の失敗は `1`、引数の誤りは `2` です。失敗の理由は `Cloud Storage:` で始まる1行で、サービスの応答本文は出力しません。
