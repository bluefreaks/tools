# codegraph-refresh

`codegraph-refresh .` は対象のワークツリーに CodeGraph のローカル索引を用意し、変更があれば同期します。CodeGraph が全件再索引を推奨した場合は再構築します。

`PATH` 上の `codegraph` に `init --yes` と、`pendingChanges` および `index.reindexRecommended` を含む `status --json` が必要です。成功は 0、子コマンドまたは状態の読み取りに失敗すれば 1 を返します。
