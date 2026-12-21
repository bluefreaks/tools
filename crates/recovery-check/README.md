# recovery-check

Terraform の復旧計画、Google Cloud の復旧設定、イメージの固定、開発用の復元を検証する CLI です。対象、時刻表、リポジトリ、ファイルは呼び出し側が指定します。各コマンドの引数は `recovery-check <command> --help` を参照してください。

- `desired --file desired.json` は SHA-256 ダイジェスト、正の鍵バージョン、スケジュールの真偽値を検証します。
- `plan` は指定した Cloud Run v2 Jobs の単一コンテナについて、適用可能な Terraform 計画が固定イメージだけを変更することを確認します。`image-swap` は標準入力の JSON オブジェクト `{"before": [...], "after": [...]}` を個別に検証します。
- `parity` は `GCP_ACCESS_TOKEN` で復旧リソースを読み取り、構成逸脱と未反映の設定を報告します。`--repository` と `--api-version` を指定すると `GH_TOKEN` で未反映の Issue を管理します。構成逸脱または対応期限超過で失敗します。
- `head-sha` は `GH_TOKEN` で GitHub ブランチの先頭コミットを読み取ります。
- `pin-image` は指定の HCL ブロック内の文字列リテラルと JSON のイメージを更新します。同じダイジェストでの再実行は更新済みファイルを変更しません。
- `access` は Google Cloud CLI を使用して復旧実行用の一時権限を開始、終了、監査します。対象プロジェクトと条件を JSON で指定します。
- `restore` は Docker 内の開発用 PostgreSQL に使い捨てデータベースを二つ作ります。移行、アーカイブ、復元、照合 SQL、検証 SQL を実行します。移行用の接続先は `RESTORE_CHECK_DATABASE_URL` の `{database}` で指定します。検証 SQL の出力は真値 `t` 一行とします。

`parity` と `head-sha` は curl を使います。`restore` は diff と移行コマンドを使います。

終了コードは成功時に 0、検証・実行失敗時に 1、引数エラー時に 2 です。
