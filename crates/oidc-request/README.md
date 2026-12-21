# oidc-request

CI の OIDC 発行エンドポイントから指定の audience のトークンを取得し、HTTPS に JSON リクエストを送る。発行 URL と発行用トークンは、引数で指定した名前の環境変数から取得する。作成したトークンは出力しない。

```sh
oidc-request --url https://api.example.com/records --audience test-audience \
  --token-url-env OIDC_URL --request-token-env OIDC_REQUEST_TOKEN \
  --retry-delay-ms 500 --retry-delay-ms 1500 --retry-status 503 \
  --json-stdin <record.json
```

`--json-stdin` を省略すると GET。指定すると標準入力の同じ内容で POST する。再試行を指定する場合は、呼び出し元でリクエストの再送が安全なことを確認する。発行リクエストは 1 回だけ実行する。HTTPS のリダイレクトは追従しない。ループバックの HTTP はテストに使える。成功時は応答本文を標準出力に書き、非 2xx や通信失敗は終了コード 1、引数エラーは 2。
