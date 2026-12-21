# dev-contract-check

CI、廃止、形式仕様、Gradle 依存関係検証の整合性を確認する CLI です。呼び出し側が入力とポリシーを指定します。

```sh
dev-contract-check ci --root . --policy ci-policy.toml
dev-contract-check lifecycle --root . --policy lifecycle.toml
dev-contract-check formal-sync --root . --manifest models/manifest.json --models models/tla --tasks tasks.toml --task verify-models
dev-contract-check gradle-parity verification-metadata.xml --policy platforms.toml
```

- `ci` は mise の CLI が認識している設定を参照し、ワークフロー、タスク、フックなどを静的に確認します。ツール一覧には固定のツール名と文字列リテラルを返す条件分岐を使用できます。
- `lifecycle` は完全な Git 履歴を必要とします。指定したタグから到達できるコミット数をビルド番号として扱います。日付は UTC を使用し、`--today YYYY-MM-DD` で指定できます。レジストリの項目と JSON Schema はポリシーが指定します。
- `formal-sync` はモデルと対象ソースの有無、シンボルの文字列一致、タスクの `sources` を確認します。モデル検査は別途 TLC で実行してください。
- `gradle-parity` は同一コンポーネント内の成果物名を比較します。規則の優先順と必要な成果物は TOML で指定します。ハッシュと署名の検証は Gradle が行います。

正常時は終了コード 0 で、標準出力に検査結果を出力します。入力の読み込みや検査に失敗した場合は終了コード 1、コマンドラインの指定に誤りがある場合は 2 です。
