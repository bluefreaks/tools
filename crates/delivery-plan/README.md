# delivery-plan

配備候補の根拠を標準入力の JSON で受け取り、入力順に候補名を返します。Git、クラウド、配備環境には接続しません。

```sh
printf '%s\n' '{"selection":{"mode":"changed"},"allow_pinned":false,"targets":[{"name":"site","forward":true,"pinned":false,"current_digest":null,"desired_digest":"new","source_changed":true}]}' | delivery-plan select
delivery-plan version --year 2030 --month 7 --revision 51 --previous 2030.7.55
```

候補の指定は `all`、`changed`、または `{"mode":"only","name":"site"}` です。比較元不明の場合は呼び出し元が `source_changed: true` を渡します。`desired_digest: null`、後退、許可のないピン留めは候補から外れます。終了コードは成功 0、入力または処理の失敗 1、引数の誤り 2 です。
