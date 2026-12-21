# git-task-run

Git の差分に応じた mise タスクの実行と、検証済みリビジョンの証跡を扱います。

- `git-task-run working-tree --upstream origin/main --base-env CHECK_BASE --commit-check committed --extra-tasks 'check-local:*' -- 'check:*'` はマージベース以降のコミットと作業ツリーを対象にします。`--all=true` は全件、`--force=true` はキャッシュの迂回、`--no-local=true` は追加タスクの省略です。
- `git-task-run pre-push --upstream origin/main -- --affected --affected-committed 'check:*'` はフックの `PRE_COMMIT_FROM_REF` と `PRE_COMMIT_TO_REF` を解決します。開始点が空または全ゼロの場合はマージベースを使います。削除と差分のない更新は省略します。
- `git-task-run proof --base COMMIT --upstream origin/main --validator cat -- check-command` はクリーンでマージコミットのない差分範囲を検証します。検証プログラムは標準入力で `{base, commits, tree}` を受け取り、検証コマンド完了後に結果を標準出力に返します。

Git と各モードで使用するコマンドを `PATH` に置き、対象のチェックアウトで実行します。典型的な成功は 0、参照や状態が不正なら 1、子プロセスが失敗した場合はその終了状態を返します。
