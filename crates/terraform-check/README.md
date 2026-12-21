# terraform-check

指定した Terraform ルートを共有プロバイダーミラーで初期化し、検証とテストを実行します。

```sh
terraform-check --mirror "$PWD/cache" --jobs 2 --require-tests ./example ./example ./sandbox
```

Terraform が PATH に必要です。対象ルートにはプロバイダーを固定した `.terraform.lock.hcl` が必要です。初期化はバックエンドを無効にし、ミラーと作業ディレクトリを分離します。テストは各ルートの `tests/*.tftest.hcl` を検出して実行します。認証情報なしで実行するには、テストを plan 専用にし、プロバイダーをモックしてください。

成功時は終了コード 0 を返します。Terraform が失敗した場合はその終了コードを返します。警告、不正な診断形式、対象不足、その他の処理エラーは終了コード 1 を返します。
