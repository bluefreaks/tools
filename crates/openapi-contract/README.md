# openapi-contract

OpenAPI の JSON から TypeScript クライアント用の型定義を生成し、操作の参照と共通部品を整えます。

```sh
openapi-contract dts --input spec.json --output src/api.d.ts \
  --operations-extension x-client-operation-ids --implicit-header authorization --referenced-only
openapi-contract expand --input spec.json > expanded.json
openapi-contract normalize --input spec.json --response-media application/problem+json > normalized.json
```

- `dts` は指定した拡張に列挙された操作を `paths` と `components` の型定義に変換します。型定義ファイルは生成に成功した後に差し替えます。
- `expand` はパスと操作のパラメーター、レスポンス、レスポンスのヘッダーのローカル参照を展開します。スキーマの参照は維持します。
- `normalize` は同じパラメーター、レスポンス、ヘッダーを `components` にまとめます。指定したメディアタイプのレスポンスは単独でも部品にします。既存のローカル参照は維持します。

入力は `paths` オブジェクトを持つ JSON です。`--input -` で標準入力から読み取れます。外部参照は取得しません。対応するスキーマは、参照、定数、列挙、合成、基本型、オブジェクト、配列です。

終了ステータスは成功時に 0、入力や生成のエラー時に 1、引数の誤りに 2 です。
