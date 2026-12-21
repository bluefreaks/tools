# aab-check

Android App Bundle 内の共有ライブラリについて、16 KiB ページ向けの ELF セグメント配置を検査します。APK の ZIP アラインメントと実機での動作は別途確認してください。

```sh
aab-check application.aab
```

対象は各モジュールの `lib/arm64-v8a/` と `lib/x86_64/` にある `.so` ファイルです。

## 結果の読み方

成功すると、標準出力にライブラリごとの結果が 1 行ずつ並びます。

```text
16kb: base/lib/arm64-v8a/libexample.so LOAD=2**14 RELRO=own-LOAD-segment
```

`LOAD` は全 LOAD セグメントの最小アラインメントです。`2**14` は 16 KiB を表します。`RELRO` は次のいずれも合格です。

| RELRO | 意味 |
| --- | --- |
| `aligned` | 終端が 16 KiB 境界に揃っている |
| `own-LOAD-segment` | 終端は揃っていないが、開始アドレスとサイズが LOAD セグメントと一致する |
| `absent` | GNU_RELRO がない |

## 終了コード

| コード | 結果 |
| --- | --- |
| 0 | 対象ライブラリがあり、すべて検査に合格 |
| 1 | 対象なし、対象パスの重複、ファイルの読み取り失敗、アーカイブの不備、または ELF の検査失敗 |
| 2 | コマンドの引数が不正 |

失敗時は理由を標準エラー出力に表示します。
