# svg-path-pack

SVG の曲線を Dart の `part` ファイルに出力する。

```sh
svg-path-pack paths.svg --output paths.g.dart --part-of renderer.dart
```

SVG 内の各 `path` に固有の英数字の `id` を指定する。先頭は英字。座標は 0.01 単位で丸め、変換のない絶対座標の M、L、Q、C、Z に対応する。出力は Base64 の文字列定数。各コマンドは 1 バイトの種別 (順に 0、1、2、3、4) に続き、各座標を符号なし 16 ビットのリトルエンディアンで格納する。

終了コードは成功時 0、入出力や SVG のエラー時 1、引数エラー時 2。
