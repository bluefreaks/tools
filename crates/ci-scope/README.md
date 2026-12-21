# ci-scope

Git の差分と mise のタスク情報から、呼び出し元の規則で CI の出力を選びます。

```sh
ci-scope workflow --config ci-policy.json --base "$BASE_SHA" --head "$HEAD_SHA"
ci-scope native --config ci-policy.json --base "$BASE_SHA" --head "$HEAD_SHA" --json
```

- `workflow` は merge base 以降の差分と `mise run --affected-json` を使います。ポリシーの `task_selector` が対象タスクを指定し、`outputs` が出力ごとにタスクタグを指定します。`full_paths` の変更や `tool_tags` の `"full"` 指定で `full_output` と全出力が真になります。`full_outputs` は全体実行または明示的なツール変更時のみ真になります。
- `tool_config_paths` の TOML は `[tools]` を比較します。同じファイルが唯一の変更理由にあたる場合は 当該ツールのタグを選びます。設定の追加・削除またはツール以外の値の変更は全体実行になります。
- `native` は二つの SHA を直接比較します。`native.platforms` に出力名ごとの `paths` と `tools`、`shared_paths` と `shared_tools` に全出力を真にする条件、`native.tool_config_paths` に比較する TOML を指定します。ネイティブのパスには Git の glob pathspec を使えます。
- 40 桁の小文字 SHA を受け取ります。ベースがすべてゼロなら全出力が真になります。リポジトリの作業ディレクトリは `--root` で変えられます。部分クローンで `GH_TOKEN` を設定したときは `git show` が `gh` の認証ヘルパーを使用します。
- 正常終了は 0 で、標準出力に `key=true|false` または `--json` で JSON オブジェクトを出力します。不正な入力と Git / mise の失敗は非ゼロで終了します。比較対象の TOML を Git が取得できない場合は全体実行に切り替えます。

```json
{
  "task_selector": "check:*",
  "full_output": "all",
  "full_paths": ["ci-policy.json"],
  "tool_config_paths": ["mise.toml", "mise.lock"],
  "tool_tags": { "node": "full", "ruff": ["check-python"] },
  "outputs": { "python": ["check-python"] },
  "full_outputs": {},
  "native": {
    "shared_paths": ["ffi/**"],
    "tool_config_paths": ["mise.toml"],
    "shared_tools": [],
    "platforms": {
      "mac": { "paths": ["mac/**"], "tools": ["swift"] }
    }
  }
}
```
