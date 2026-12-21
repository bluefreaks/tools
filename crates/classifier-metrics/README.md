# classifier-metrics

グループごとに二値分類の集計、適合率、再現率、適合率の Wilson 95% 信頼区間の下限を算出する。

```sh
classifier-metrics < predictions.json > metrics.json
```

標準入力は `{id, group, label, prediction}` の JSON 配列。ID は一意、グループは文字列配列、ラベルは `positive` または `negative`。予測には `abstain` も使える。標準出力はグループ名順の集計行の JSON 配列。分母がゼロの指標は `null`。再現率の分母には正例の棄権を含む。合否基準は呼び出し元が決める。

多クラス分類の混同行列は `classifier-metrics matrix` で集計する。標準入力の `expectedLabels` と `predictedLabels` は各軸のラベルの順序、`observations` は `[正解ラベル, 予測ラベル]` の配列。標準出力は指定した順序の二次元配列。軸外のラベルや重複する軸ラベルを拒否する。

終了コードは成功時に 0、入力や出力のエラーで 1、引数エラーで 2。
