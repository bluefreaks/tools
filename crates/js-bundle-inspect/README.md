# js-bundle-inspect

JavaScript バンドルの静的な依存関係、評価順、ソースマップと起動時のサイズを調べます。

- `js-bundle-inspect analyze --directory dist --entry index.js` は静的な相対 import と再エクスポートをたどり、JSON に評価順、非圧縮と gzip のバイト数、チャンクごとのソースパスを出力します。バンドル内にないモジュールや動的 import は起動時のサイズに含めません。ソースマップは外部のバージョン 3 を読みます。
- `js-bundle-inspect check-static src/entry.ts` は動的 import を禁止します。ディレクトリを渡すとその下の `.js` ファイルを再帰的に検査します。
- 成功は終了コード 0、動的 import の検出や読み込み・解析の失敗は 1、引数エラーは 2。
