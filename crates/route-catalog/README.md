# route-catalog

経路の親子関係とパス変数を検証し、祖先と変数の一覧を出力する。

```sh
route-catalog --root root < routes.json > resolved.json
```

標準入力は `routes` と `resolvers` を持つ JSON。経路は `{id, parent, path, resolver?}`。リゾルバーは名前から変数名配列への対応表。パスの `:` で始まる区間とリゾルバーの変数は同じ順で一致する必要がある。親が存在しない経路、重複、循環を拒否する。標準出力は入力順の `{id, parameters, trail}` の JSON 配列。祖先は上から直近の親までを含み、指定のルート識別子を含まない。

終了コードは成功時に 0、入力や出力のエラーで 1、引数エラーで 2。
