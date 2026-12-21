# asc-plan

`asc` の JSON 応答から App Store の更新対象や TestFlight のメタデータ変更を計画する。ストアへの通信や更新は実行しない。

```sh
asc-plan version --target 1.2.3 --live READY_FOR_DISTRIBUTION \
  --editable PREPARE_FOR_SUBMISSION <versions.json

asc-plan metadata --review review.json \
  --review-field 'contactEmail:--contact-email:EXAMPLE_REVIEW_EMAIL' \
  --localization-field 'description:--description:EXAMPLE_DESCRIPTION' \
  <localizations.json
```

`version` は `asc versions list` の全ページを標準入力から読む。`--live`、`--settled`、`--editable` は各状態に対する呼び出し側の方針を指定する。結果の `action` は `update`、`adopt`、`create`、`stop` のいずれか。

`metadata` はレビュー情報のリソースと `asc testflight app-localizations list` の全ページを読む。変更には環境変数名だけを含め、値は出力しない。必要な項目に値がない場合は `missing` に出力する。

成功時は JSON を出力する。 `stop` と `missing` は呼び出し側が扱う計画結果。入力エラーは終了コード 1、引数エラーは 2。
