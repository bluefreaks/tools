# run-budget

同時に進む処理の支出を整数単位で予約し、結果に応じて精算する。

```sh
printf '%s\n' \
  '{"kind":"reserve","id":1,"upper_bound":40}' \
  '{"kind":"settle","id":1,"usage":{"kind":"unreported"}}' |
  run-budget --maximum 100
```

標準入力は JSON Lines。正確な費用が得られたら `{"kind":"reported","charge":N}`、請求なしは `{"kind":"not_billed"}`、請求額不明は `{"kind":"unreported"}` で精算する。不明時は予約上限を請求額として扱う。標準出力は要求ごとの結果と累計の JSON Lines。上限超過のおそれがある予約を拒否したら、その実行の新規予約を止める。呼び出し元が実際の処理、費用の単位、再試行を管理する。ツールは処理を起動せず、状態はプロセスの間だけ保持する。

終了コードは正常終了で 0、不正な要求、未精算の予約、または入出力エラーで 1、引数エラーで 2。
