# asc-plan

`asc` の JSON 応答から TestFlight のメタデータ変更を計画する。ストアへの通信や更新は実行しない。

```sh
asc-plan metadata --review review.json \
  --review-field 'contactEmail:--contact-email:EXAMPLE_REVIEW_EMAIL' \
  --localization-field 'description:--description:EXAMPLE_DESCRIPTION' \
  <localizations.json
```

`metadata` はレビュー情報のリソースと `asc testflight app-localizations list` の全ページを読む。変更には環境変数名だけを含め、値は出力しない。必要な項目に値がない場合は `missing` に出力する。

成功時は JSON を出力する。 `missing` は呼び出し側が扱う計画結果。入力エラーは終了コード 1、引数エラーは 2。
