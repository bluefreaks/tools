# ci-baseline

GitHub Actions の実行履歴とローカル Git の先祖関係から、検証済みのコミットを選びます。`gh` の認証に従い、指定リポジトリに Actions の読み取り権限が必要です。

```sh
ci-baseline base --repo example/widgets --branch main --workflow checks.yml \
  --head "$HEAD_SHA" --event push --ignore cancelled
ci-baseline has --repo example/widgets --branch main --workflow checks.yml \
  --head "$HEAD_SHA" --event push --job 'Unit tests'
ci-baseline latest --repo example/widgets --branch main --workflow checks.yml \
  --event push --event workflow_dispatch --job 'Unit tests' \
  --compare-ref HEAD --compare-path .github/workflows
```

- `base` は `--head` の先祖のうち、最新の有効な実行が成功した最初のコミットを返します。該当しないときは 40 桁のゼロを返します。`--invalidate-on-failure EVENT` は、指定イベントの最後の成否が失敗なら、それ以前の成功を無効にします。
- `has` は指定 SHA の最新の有効な実行で指定ジョブが成功したかを `true` または `false` で返します。
- `latest` は先祖を順に確認し、最新の有効な実行に指定ジョブの成功がある最初のコミットを返します。`--compare-ref` と `--compare-path` を指定すると、そのコミットと各 ref に対象ファイルの差がない場合に限り SHA を返します。該当しないときは標準出力が空になります。
- 完了した指定イベントの実行が対象です。`--ignore` は繰り返せます。履歴の検索は直近の API 100 件と first-parent 最大 500 件が対象です。ジョブ一覧は全ページを読みます。
- 一時的な HTTP 429 / 500 / 502 / 503 は 1 秒、2 秒、4 秒後に再試行します。API 呼び出しごとに 60 秒でタイムアウトします。正常終了は 0 で、API、Git、入力のエラーは非ゼロです。
