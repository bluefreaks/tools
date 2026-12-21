# png-visible

PNG の最初の画像に透明度が 0 より大きいピクセルがあるかを検証します。

- `png-visible input.png` または `png-visible < input.png`
- 入力は最大 16 MiB、展開した 1 フレームは最大 128 MiB。
- 正常時は標準出力に `true` または `false` を出力し、終了コードは 0。不正な PNG や読み込み失敗は 1、引数エラーは 2。
