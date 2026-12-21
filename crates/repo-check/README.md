# repo-check

Git リポジトリのファイル、文言、文書およびコミットを検査する。

```sh
repo-check hygiene --config file-policy.toml --working-tree
repo-check terms --config copy-policy.toml --from-ref main --to-ref HEAD
repo-check docs --config doc-policy.toml --overview PURPOSE.md --glossary TERMS.md
repo-check trailers --config commit-policy.toml --commit-file .git/COMMIT_EDITMSG
repo-check secrets --config secret-paths.toml --gitleaks-config gitleaks.toml --working-tree
repo-check branch --branch feature/hello --pattern '^feature/[a-z]+$' --guidance 'must use feature/<slug>'
```

Git を呼ぶ検査は作業ツリーのルートで実行する。パスを個別指定する場合は
`hygiene` または `terms` の末尾に `-- PATH …` を渡す。差分は比較元との
マージベースを基準に選び、内容は現在の作業ツリーから読む。`hygiene` は
通常 Git インデックスの実行ビットを参照し、`--working-tree` ではディスク上の
実行ビットも検査する。`secrets` には Gitleaks が必要で、初回履歴の処理には
`tar` を使う。`trailers --committed` は別途 `committed` が必要。

設定は呼び出し側で管理する。`hygiene` はサイズ上限、正規表現による
パス・行の規則を読み込む。`terms` はグロブによる適用先、文言の抽出形式、
正規表現による文言・キーの規則を読み込む。
除外対象のファイルを JSON で渡す場合は、設定の `registry.entries` と
`registry.paths` に各配列の JSON Pointer を指定する。`docs` は見出し、表、
書記素の上限を検査する。`trailers` はキー別の書式、禁止行と条件付き必須
キーを検査する。`secrets` のパス規則は Git pathspec として渡す。
ファイル名は UTF-8 を使用する。

成功は 0、違反または検査エラーは 1、コマンドラインの構文エラーは 2。
検査ごとの引数は `repo-check <command> --help` で確認できる。
