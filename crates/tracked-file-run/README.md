# tracked-file-run

Git に追跡されているファイルを選択し、検証・整形コマンドを実行します。

```sh
tracked-file-run --pathspec='*.md' --run=rumdl --arg=check --arg=--
tracked-file-run --pathspec='*.toml' --check toml
```

`--` の後ろにパスを指定すると、そのリストを使います。消えたファイルはスキップし、`--exclude-symlinks` はリンクを経由するパスも除外します。`--input nul-stdin` はパスを NUL 区切りで渡し。`--check yaml` は複数ドキュメントの YAML に対応します。既定の引数モードではコマンドラインの長さを制限するため分割します。`--shell-under DIR` は指定ディレクトリの候補を `.sh` とシェルのシバンを持つファイルに絞ります。

macOS と Linux で実行できます。対象なし・成功は 0、入力や処理に失敗すれば 1、NUL 入力の子プロセスが失敗すればその終了コードを返します。
