# BLUE FREAKS tools

BLUE FREAKS の開発・運用で使うコマンドラインツール集です。

| 目的 | コマンド |
| --- | --- |
| Android App Bundle の 16 KiB ページ向け ELF 配置を検査する | [`aab-check`](crates/aab-check/README.md) |
| Android の統合済みマニフェストを検査する | [`android-manifest-check`](crates/android-manifest-check/README.md) |
| Flutter の翻訳ファイルやキーの不足を見つける | [`arb-check`](crates/arb-check/README.md) |
| App Store Connect のバージョンと提出手順を決める | [`asc-plan`](crates/asc-plan/README.md) |
| Git の履歴から CI 検証済みの基準コミットを選ぶ | [`ci-baseline`](crates/ci-baseline/README.md) |
| 変更パスと mise のタスクから CI の実行範囲を選ぶ | [`ci-scope`](crates/ci-scope/README.md) |
| 二値分類の適合率・再現率と信頼区間を集計する | [`classifier-metrics`](crates/classifier-metrics/README.md) |
| コード検索用のインデックスを更新する | [`codegraph-refresh`](crates/codegraph-refresh/README.md) |
| 画面の経路と翻訳から Dart のタイトルとパンくずを生成する | [`dart-localized-routes`](crates/dart-localized-routes/README.md) |
| SDK とソースに対応する Dart AOT スナップショットを再利用する | [`dart-snapshot-run`](crates/dart-snapshot-run/README.md) |
| 配備候補を根拠に照らして選ぶ | [`delivery-plan`](crates/delivery-plan/README.md) |
| 移行と配備の各段階を順番に実行する | [`deployment-cutover`](crates/deployment-cutover/README.md) |
| 配備時の入力と記録を照合する | [`deployment-evidence`](crates/deployment-evidence/README.md) |
| デザイントークンを検査して CSS やソースに変換する | [`design-token-compile`](crates/design-token-compile/README.md) |
| CI やライフサイクルの規則と設定を照合する | [`dev-contract-check`](crates/dev-contract-check/README.md) |
| 多言語文書の公開版を照合し改訂を記録する | [`document-revisions`](crates/document-revisions/README.md) |
| 2 回の評価の対応と欠落、値の変化を集計する | [`eval-pairs`](crates/eval-pairs/README.md) |
| イベント定義から Dart と分析基盤用の設定を生成する | [`event-contract-codegen`](crates/event-contract-codegen/README.md) |
| mise の生成タスクを実行し生成物の差分を調べる | [`generation-check`](crates/generation-check/README.md) |
| 過去の Git リビジョンでコマンドを実行して結果を記録する | [`git-replay-fixture`](crates/git-replay-fixture/README.md) |
| 差分に応じて検証を実行し、検証したリビジョンを記録する | [`git-task-run`](crates/git-task-run/README.md) |
| 依存キャッシュを共有して作業ツリーごとに Gradle を実行する | [`gradle-cache-test`](crates/gradle-cache-test/README.md) |
| JavaScript の依存関係、評価順、起動時のサイズを調べる | [`js-bundle-inspect`](crates/js-bundle-inspect/README.md) |
| ログやテスト結果から機密値を除いて記録する | [`log-evidence`](crates/log-evidence/README.md) |
| SQL マイグレーションの追加順を Git の履歴と照合する | [`migration-order-check`](crates/migration-order-check/README.md) |
| CI の OIDC トークンを使って HTTPS リクエストを送る | [`oidc-request`](crates/oidc-request/README.md) |
| 既存クライアントと候補サーバーの API 互換性を判定する | [`openapi-compat`](crates/openapi-compat/README.md) |
| OpenAPI を正規化し TypeScript の型定義を生成する | [`openapi-contract`](crates/openapi-contract/README.md) |
| OpenAPI から Dart のクライアントとモデルを生成する | [`openapi-dart`](crates/openapi-dart/README.md) |
| OpenStreetMap から駅・施設・目印の一覧を生成する | [`osm-place-catalog`](crates/osm-place-catalog/README.md) |
| 複数ページの記録から条件に合うイベントを抽出する | [`paged-record-lookup`](crates/paged-record-lookup/README.md) |
| PostgreSQL のアーカイブを検査し復元する | [`pg-archive-restore`](crates/pg-archive-restore/README.md) |
| SQL の結果列と指定した行型を照合する | [`pg-query-check`](crates/pg-query-check/README.md) |
| PostgreSQL の匿名化用 SQL を生成し対象範囲を監査する | [`pg-sanitization-plan`](crates/pg-sanitization-plan/README.md) |
| Google Play に AAB を登録しトラックの配信状態を確認する | [`play-release`](crates/play-release/README.md) |
| PNG に透明でない画素があるか調べる | [`png-visible`](crates/png-visible/README.md) |
| マイグレーション履歴と統合後のデータベースの差を調べる | [`postgres-migration-proof`](crates/postgres-migration-proof/README.md) |
| 作業ツリーごとにローカル PostgreSQL を準備する | [`postgres-worktree`](crates/postgres-worktree/README.md) |
| プルリクエストの結果を Markdown に記録する | [`pr-outcome-record`](crates/pr-outcome-record/README.md) |
| コマンドの実行時間、プロセス分離、ローカルポートを管理する | [`process-guard`](crates/process-guard/README.md) |
| プロンプトのレビュー用 Markdown を生成する | [`prompt-snapshot`](crates/prompt-snapshot/README.md) |
| 変更の影響を受ける Dart パッケージのテストを実行する | [`pub-workspace-tests`](crates/pub-workspace-tests/README.md) |
| 白背景と黒背景の画像から透過 WebP と制御用画像を生成する | [`raster-matte`](crates/raster-matte/README.md) |
| 復旧計画と復元設定を検証する | [`recovery-check`](crates/recovery-check/README.md) |
| 配備用の依存アーカイブを作成しファイルのハッシュを記録する | [`release-artifact`](crates/release-artifact/README.md) |
| Git タグの履歴と配備先ごとの変更根拠を集計する | [`release-provenance`](crates/release-provenance/README.md) |
| GitHub のタグとリリースを照合し必要な場合に作成する | [`release-ref`](crates/release-ref/README.md) |
| 指定したリビジョンの変更行と由来を調べる | [`release-source`](crates/release-source/README.md) |
| Git で管理する文書、文言、ファイル、コミットを検査する | [`repo-check`](crates/repo-check/README.md) |
| 経路の親子関係とパス変数を検証する | [`route-catalog`](crates/route-catalog/README.md) |
| 並行処理の費用を予約し実績に応じて精算する | [`run-budget`](crates/run-budget/README.md) |
| Git の変更範囲に応じて Oxlint を実行する | [`scoped-lint`](crates/scoped-lint/README.md) |
| スクリーンショットの一覧と見本画像を生成する | [`screenshot-gallery`](crates/screenshot-gallery/README.md) |
| 移行 SQL とトランザクション境界を Squawk で検査する | [`squawk-migration-check`](crates/squawk-migration-check/README.md) |
| SVG の曲線を Dart のソースに変換する | [`svg-path-pack`](crates/svg-path-pack/README.md) |
| プロバイダを共有して Terraform を初期化・検証する | [`terraform-check`](crates/terraform-check/README.md) |
| Terraform のプラン、状態、適用記録を照合する | [`terraform-evidence`](crates/terraform-evidence/README.md) |
| Terraform の自動適用前に手動確認が必要な変更を抽出する | [`terraform-plan-review`](crates/terraform-plan-review/README.md) |
| 一時ディレクトリを分けてモデルごとに TLC を実行する | [`tlc-run`](crates/tlc-run/README.md) |
| Git の追跡対象を選んで検証や整形を実行する | [`tracked-file-run`](crates/tracked-file-run/README.md) |
| Zig で C ソースを WebAssembly に変換する | [`wasm-c-build`](crates/wasm-c-build/README.md) |
| WebP が静止画か指定フレーム数以上の動画かを検査する | [`webp-frames-check`](crates/webp-frames-check/README.md) |
| Xcode のビルド設定と成果物を検証する | [`xcode-build-tools`](crates/xcode-build-tools/README.md) |

[Releases](https://github.com/bluefreaks/tools/releases) から OS (Linux / macOS) と CPU (ARM64 / x86_64) に合う `tools-*.tar.gz` をダウンロードして展開します。使うコマンドを `PATH` の通った場所に置き、引数は `--help` で確認します。

対応範囲は BLUE FREAKS の必要に応じて決めます。外部向けの互換性維持や個別サポートは保証しません。

[MIT License](LICENSE) · 依存ライブラリのライセンスは配布物の `THIRD_PARTY.txt` に収録しています。
