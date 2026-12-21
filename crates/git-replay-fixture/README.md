# git-replay-fixture

Git リビジョンの作業ツリーでプローブを実行し、JSON の記録をまとめて保存します。実行コマンド、入力、メタデータ、保存先は呼び出し元が指定します。

```sh
git-replay-fixture --repo ./example --recipe recipe.json --out fixture.json
```

```json
{
  "revision": "v1.0.0",
  "metadata": {"suite": "upgrade"},
  "setup": [
    {"cwd": ".", "command": ["make", "prepare"], "skip_if_file": "build/ready"}
  ],
  "probe": {
    "cwd": ".",
    "stage_parent": "tests",
    "command": ["sh"],
    "entry": "capture.sh",
    "files": [{"source": "capture.sh", "name": "capture.sh"}]
  },
  "captures": {"state": "STATE_PATH"}
}
```

`source` はレシピの位置を基準に解決します。セットアップとプローブの `cwd` は対象作業ツリーからの相対パスです。
`stage_parent` はプローブの作業ディレクトリ内に既に存在するディレクトリです。実行ごとにその直下に一時ディレクトリを作成し、プローブコマンドの最後の引数にそこへのエントリファイルの相対パスを渡します。
プローブは指定された環境変数のパスに JSON オブジェクトを出力します。すべて有効なら `captures` のキー、`metadata`、解決済みの `commit` を単一の JSON オブジェクトとして保存します。

既定では一時の detached worktree を作成します。`--worktree` は指定リビジョンの既存の作業ツリーを再利用し、複数の再実行を直列化します。
セットアップはその作業ツリー内で実行されます。信頼するリビジョンとレシピを使用してください。
保存先は同じファイルシステム上で原子的に置き換えます。同じ保存先で同時に実行すると最後に完了した書き込みが残ります。

終了コードは成功時に 0、処理の失敗時に 1、引数の不備で 2 です。
