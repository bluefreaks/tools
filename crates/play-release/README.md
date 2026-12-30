# play-release

Google Play の既存の edit API を使って AAB を登録し、指定トラックへの配信を確認する。入力に使うアプリ、トラック、版、言語、更新内容と実行時の承認は呼び出し元が指定する。アクセストークンは `GOOGLE_PLAY_ACCESS_TOKEN` または `--token-env` で指定する環境変数から読む。

```sh
play-release publish --package-name example.app --version-code 42 \
  --release-name '1.2.0 (42)' --locale ja-JP --release-notes-file notes.txt \
  --bundle signed.aab --sha256 "$EXPECTED_DIGEST" \
  --track internal --track beta

play-release promote --package-name example.app --version-code 42 \
  --release-name '1.2.0 (42)' --locale ja-JP --release-notes-file notes.txt \
  --track production --mode submit --rollout-fraction 0.1 --dry-run
```

- `publish` は指定の SHA-256 のみを採用する。全トラックが採用済みの場合は edit を適用せずに閉じる。
- Google Play で審査中の変更がある間、変更は適用されずに失敗する。`--dry-run` は edit を適用しないため、審査中かどうかを確かめない。
- リリース一覧の API には、アプリ全体で共有される非公開の小さな上限がある。採用済みの版を `submit` で再実行した時だけ、審査の状態を読むために1回使う。
- `promote` は `--mode` で操作を選ぶ。`--dry-run` でも版の照合に一時的な edit が必要になる。edit は適用しない。
  - `stage` は下書きを登録する。同じ下書きなら変更せず、対象がすでに下書き以外なら拒否する。
  - `submit` は審査に提出する。`--rollout-fraction` が 1 未満の場合は段階的配信になる。同じ版で再実行すると割合を変更し、停止した配信を再開する。指定した状態と割合に一致し、審査中・承認後の公開待ち・公開済みのいずれかなら再提出しない。完了済みの版がないトラックでは 1 未満の割合を拒否する。
  - `halt` は進行中の段階的配信を停止する。
  - `release` は進行中の段階的配信を 100% にして完了する。
- 却下された審査が未解決の間、Google Play は API から審査に送る変更を拒否する。`stage` は審査に送らない下書きとして登録し、結果に `changesNotSentForReview` を付ける。ほかの操作は edit を適用せずに失敗し、Play Console で必要な対応を示す。
- 成功時は標準出力に JSON の結果を出力する。失敗時は標準エラーに診断を出し、終了コード 1 を返す。CLI の引数エラーは 2。
- 同一アプリへの変更は呼び出し元で直列化する。作業中の edit は Play Console や別の API 利用者による操作の影響を受ける。変更を適用できたか不明な場合は、同じ入力で状態を読み直して再実行できる。
