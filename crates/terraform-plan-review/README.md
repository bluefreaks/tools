# terraform-plan-review

保存済み Terraform プランの JSON を読み取り、自動適用の前に手動確認が必要な変更を報告します。

```sh
terraform show -json /tmp/example.tfplan | terraform-plan-review review-policy.json 2 example
```

引数は順にポリシーファイル、`terraform plan -detailed-exitcode` の終了コード（`0` または `2`）、環境名です。ポリシーには保護対象のリソース型と属性、アドレス別の確認理由、環境別の例外、IAM・アクセス・復旧ジョブの判定条件を指定します。イメージの差し替え判定には、ポリシーで指定した `recovery-check` コマンドが必要です。

判定できた場合は終了コード 0 で、手動確認の理由を標準出力へ一行ずつ返します。理由が空の場合に呼び出し元が自動適用を続行できます。ポリシーの読み込み、JSON の読み取り、外部コマンドの起動に失敗した場合は 1、引数の誤りは 2 です。
