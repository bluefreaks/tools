# git-task-run

検証したリビジョンの範囲と、その証跡を扱います。

- `git-task-run proof --base COMMIT --upstream origin/main --validator cat -- check-command` はクリーンでマージコミットのない差分範囲を検証します。検証プログラムは標準入力で `{base, commits, tree}` を受け取り、検証コマンド完了後に結果を標準出力に返します。

Git と、指定する検証プログラムを `PATH` に置き、対象のチェックアウトで実行します。典型的な成功は 0、参照や状態が不正なら 1、子プロセスが失敗した場合はその終了状態を返します。
