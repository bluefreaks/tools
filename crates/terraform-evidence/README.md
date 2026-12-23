# terraform-evidence

Terraform の保存済みプラン、公開出力、ステートのスナップショット、GitHub の適用記録を扱います。

```sh
terraform-evidence plan --environment demo --mode plan --plan /tmp/demo.tfplan \
  --cache /tmp/providers --public-output public_settings \
  --output /tmp/step-output --summary /tmp/summary
terraform output -json | terraform-evidence manifest --fixture examples.json \
  --environment demo --output-name public_settings --reject-key '(?i)secret' \
  --max-bytes 49152 --receipt
```

`sources-satisfied` は標準入力に JSON 配列のパス指定を受け取り、適用済みリビジョンが対象を満たすか `true` または `false` を出力します。`check-receipt` は標準入力に `receipt`（`id`、`ref`、`sha`）と `intent_id` を受け取り、新しい書き込みの保留と適用記録の Git 履歴を検証します。

`check-inputs` は標準入力の `manifest` オブジェクトに含まれる文字列の値を、GitHub Environment に公開された値と照合します。公開側にだけある項目は許容します。適用記録より新しい書き込み要求、値の差分、読取エラーは終了コード 1 を返します。Deployments の認証は `gh` に従い、Environment 変数の読取に使うトークンの環境変数名は `--manifest-token-env` で指定します。

各サブコマンドの引数は `terraform-evidence <command> --help` を参照してください。対象のルート、CI 判定、適用記録の名前、分類ポリシー、認証環境は呼び出し元が指定します。Terraform、Git、AWS CLI、GitHub CLI は使用するサブコマンドに応じて PATH に必要です。

`plan` は実行結果を出力ファイルに書き込みます。ドリフト、手動確認が必要な変更、復旧時の未適用差分は終了コード 1 を返します。Terraform のプランが失敗した場合はその終了コードを返します。ほかの処理エラーは 1、成功は 0 です。

`--mode drift` は、Terraform の外で変わった項目のうち、適用すると元に戻るものだけをドリフトとして数えます。ジョブの実行回数のようにプロバイダーだけが書く項目は数えません。
