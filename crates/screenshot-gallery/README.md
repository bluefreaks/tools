# screenshot-gallery

スクリーンショットの PNG 一覧と、ラベル付きのコンタクトシートを生成する。

```sh
screenshot-gallery --root ./screenshots [target] [--reference-dir ./reference]
```

ルート直下の各対象ディレクトリにある PNG を読み、対象ごとに `contact_sheet.png` を出力する。ルートに全対象の `index.html` を生成する。ファイル名に `dark` または `night` を含む画像を先に並べる。`diff_` で始まる PNG と既存のシートは入力から除外する。参照 PNG は対象ディレクトリ、参照ルートの順に同名のものを探し、該当する画像の隣に置く。

シートは最大 4 列、画像は幅 360 px まで、総面積は 8,000 万画素まで。画像名は UTF-8。終了コードは成功時 0、入出力や画像のエラー時 1、引数エラー時 2。
