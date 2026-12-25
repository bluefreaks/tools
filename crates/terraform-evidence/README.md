# terraform-evidence

Terraform の保存済みプラン、公開出力、GitHub の適用記録を扱います。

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

各サブコマンドの引数は `terraform-evidence <command> --help` を参照してください。対象のルート、CI 判定、適用記録の名前、分類ポリシー、認証環境は呼び出し元が指定します。Terraform、Git、GitHub CLI は使用するサブコマンドに応じて PATH に必要です。

`plan` は実行結果を出力ファイルに書き込みます。ドリフト、承認のない変更、復旧時の未適用差分は終了コード 1 を返します。Terraform のプランが失敗した場合はその終了コードを返します。ほかの処理エラーは 1、成功は 0 です。

変更のあるプランは、`--mode plan` と `--mode reconcile` のどちらでも `--review-program` に渡して審査します。審査プログラムは標準入力から `terraform show -json` の内容を受け取ります。そこには、各リソースとルート出力が読むリソースの一覧 `dependencies` を加えてあります。返す JSON は次の形です。

```json
{
  "complete": true,
  "blocks_delivery": false,
  "held": [
    { "address": "a.b", "reason": "…", "effect": "…", "undo": "…", "digest": "0123456789abcdef" }
  ]
}
```

`held` のうち、`--approval-range` のコミットが `--approval-trailer` のトレーラーで指紋（`digest`）を挙げたものは承認済みとして扱います。残りがあれば、理由、影響、戻し方、承認に使うトレーラーをログのエラーとサマリーに書きます。`plan` は終了コード 1 を返し、状態をロックせず、保存したプランを消します。`reconcile` は何も適用できない状態で成功し、残った変更を出力 `pending` に書きます。これを `manifest --receipt --pending` に渡すと、適用記録に残せます。`--already-held` に渡した指紋の変更は、ほかの人が待っているものとして通知だけを出し、承認を求めません。`complete` が偽のプランと、審査プログラムの失敗は終了コード 1 です。

`reconcile` は、最後にすべてを適用した記録から対象のコミットまでを `approval_range` に出力します。変更を残した記録は、入力が変わるか、新しいトレーラーが増えるまで、もう一度プランを作りません。`--prerequisite` の環境に承認待ちの変更が残っていれば、そのアドレスを `prerequisite_held` に出力します。`plan --mode reconcile --prerequisite-held` に渡すと、同じアドレスを変えるプランは、承認待ちと同じように何も適用せず、`pending` を書いて先の環境を待ちます。適用記録が残るので、その変更に依存しない配備は進みます。先の環境を承認するトレーラーが増えると、もう一度プランを作ります。ほかのプランは進みます。

`--mode preview` は範囲と、共有ブランチですでに承認を待っている変更の指紋 `already_held` だけを出力します。

`preview` は、まだ共有ブランチにないコミットのプランを CI に作らせます。コミットを一時的な ref で送り、指定したワークフローを `environment`、`mode=plan`、`revision` の入力で起動し、承認の要る変更があれば終了コード 1 を返します。共有ブランチと入力が同じ環境と、同じ入力で一度通ったコミットは飛ばします。

`--mode drift` は、Terraform の外で変わった項目のうち、適用すると元に戻るものだけをドリフトとして数えます。ジョブの実行回数のようにプロバイダーだけが書く項目は数えません。
