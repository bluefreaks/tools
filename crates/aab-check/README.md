# aab-check

Android App Bundle 内の共有ライブラリが 16 KiB ページ向けの ELF 配置要件を満たすか検査します。

```sh
aab-check application.aab
```

対象は各モジュールの `lib/arm64-v8a/` と `lib/x86_64/` 直下の `.so` ファイルです。APK の ZIP アラインメントと実機での動作は別途確認してください。

## 結果の読み方

すべて合格すると、ライブラリごとに 1 行ずつ標準出力に書き出します。

```text
16kb: base/lib/arm64-v8a/libexample.so LOAD=2**14 RELRO=own-LOAD-segment
```

`LOAD` は全 LOAD セグメントの最小アラインメントです。各 LOAD セグメントのアラインメントは、バイト単位で `2**14` (16 KiB) 以上の 2 の累乗である必要があります。

`RELRO` は次のいずれも合格です。

| RELRO | 意味 |
| --- | --- |
| `aligned` | GNU_RELRO の終端が 16 KiB 境界に揃っている |
| `own-LOAD-segment` | 終端は揃っていないが、開始アドレスとサイズが 1 つの LOAD セグメントと一致する |
| `absent` | GNU_RELRO がない |

## 終了コード

| コード | 結果 |
| --- | --- |
| 0 | 対象ライブラリがあり、すべて合格 |
| 1 | 対象なし、対象パスの重複、入出力の失敗、アーカイブの不備、または ELF の検査失敗 |
| 2 | コマンドの引数が不正 |

失敗時は理由を標準エラー出力に表示します。
