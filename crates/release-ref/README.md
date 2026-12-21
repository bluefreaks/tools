# release-ref

GitHub リポジトリの軽量タグを照合し、タグまたは GitHub Release を必要に応じて一度だけ作成する。タグ名、コミット、祖先条件、リリース本文、API 版、認証は呼び出し側で指定する。 `git` と認証済みの `gh` が必要。

```sh
release-ref --repo example/project --api-version 2026-03-10 --tag v1.2.0 \
  resolve --reachable-from HEAD
release-ref --repo example/project --api-version 2026-03-10 --tag v1.2.0 \
  create --commit "$COMMIT"
release-ref --repo example/project --api-version 2026-03-10 --tag v1.2.0 \
  publish --reachable-from HEAD --title v1.2.0 <notes.md
```

`resolve` はコミット SHA、`create` は出力なし、`publish` は SHA と結果の JSON を返す。必要なら `--root` でローカルリポジトリを、`publish --latest` で最新リリースの指定を行う。注釈付きタグと、既存タグが別のコミットを指す場合はエラー。失敗は終了コード 1、引数エラーは 2。
