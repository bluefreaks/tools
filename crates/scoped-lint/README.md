# scoped-lint

Git の変更パスを設定ファイルのルールに照らし、影響のある範囲で Oxlint を実行します。

```sh
scoped-lint --config scopes.toml --base HEAD~1 --include-worktree \
  --jobs-per-cpus 3 --min-jobs 2 --max-jobs 4 --ci-jobs 1 \
  --default-threads 2 -- oxlint
```

```toml
full_run_pattern = '^settings/'
fallback_pattern = '\\.[jt]s$'

[[scopes]]
name = "library"
directory = "library"

[[rules]]
pattern = '^library/'
scopes = ["library"]
```

パスごとに最初に一致したルールを使います。`full_run_pattern` に一致するパス、ルールがなく `fallback_pattern` に一致するパス、基準コミットの指定がない実行では全範囲を確認します。呼び出すコマンドは `--threads` に対応している必要があります。`exclude_other_scopes = true` の範囲では、他の範囲を `--ignore-pattern` で除きます。

終了コードは全範囲で成功した場合と該当範囲がない場合に `0`、失敗時に `1`、引数の不備に `2` です。
