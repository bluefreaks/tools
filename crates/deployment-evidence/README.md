# deployment-evidence

配備の公開入力と時刻付き証跡を検証する。すべてのサブコマンドは標準入力から JSON を読み、標準出力に JSON を返す。

| コマンド | 入力と結果 |
| --- | --- |
| `snapshot --max-bytes 49152` | 文字列値のオブジェクトから、キー順を固定し DEL をエスケープした SHA-256 のダイジェスト付きスナップショットを作る。 |
| `select --mode transition --boundary 5000` | `id`、`created`、`trusted` の一覧から候補 ID を新しい順に返す。`transition` は隣接する二件、`latest` と `current` は一件を選ぶ。`current` は未来や信頼されていない記録をエラーにする。 |
| `latest-status --started 1000 --boundary 5000` | `time` と `accepted` の一覧から、指定範囲内の同時刻の重複がない最新の承認時刻を返す。 |
| `confirm --started 1000 --boundary 5000` | 最初の承認時刻を検証する。`null` も入力できる。 |
| `match-observations` | `before` と `after` にそれぞれ `available`、`cutoff`、`observations` を指定する。`id`、`observed`、`recorded`、`confirmed`、`inventory` を持つ観測から、両側で一意かつインベントリが一致する組の ID を返す。 |

時刻は Unix エポックからのミリ秒。承認時刻と観測時刻の上限は排他的。呼び出し元がページ取得、信頼元の判定、データの抽出を行う。標準入力の上限は 128 MiB。

終了コードは 0 が処理成功で、証跡が不足している場合は `null` を返す。不正な入力や処理失敗は 1、引数の書式エラーは 2。
