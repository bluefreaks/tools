# raster-matte

黒背景と白背景の画像から前景の透過 WebP、制御テクスチャ、接地プロファイルを生成する。単独の画像も不透明な WebP に変換できる。

```sh
raster-matte --root ./images --manifest textures.json --template metadata.j2 --metadata metadata.txt
raster-matte --root ./images --manifest textures.json --template metadata.j2 --metadata metadata.txt --check
```

- マニフェストの `mattes` に `dark`、`light`、出力先の `color`、`controls`、`profile` と、調整値の `options` を指定する。パスは `--root` からの相対パス。各組の入力サイズを揃える。黒と白の差で不透明度を推定し、接地位置、輪郭、色の変化、縦方向の重みを各テクスチャに記録する。
- `options` は `band` (接地帯の割合)、`height` (基準サイズに対する高さ)、`fit` (`contain` または `cover`)、`gradient` を取る。`gradient.profile` は `constant`、`smoothstep_to_row` (`bottom` に入力の行を指定)、`squared_smoothstep` のいずれか。
- 単独の画像は `pictures` に `input`、`output`、座標の配列 `points` を指定する。座標は画像内の `x` と `y` で表す。各組、単独画像、座標の `context` はメタデータのテンプレートに渡す任意の JSON。
- `settings` で不透明度の閾値、エッジ処理、制御テクスチャの縮尺、基準サイズ、色の検出と接地の範囲を指定する。`encodings` の `color`、`controls`、`profile`、`picture` に `max_bytes` と `cwebp` の引数配列を指定する。
- テンプレートには `mattes` と `pictures` を渡す。各項目に `context`、`width`、`height`、対応する出力パスを含む。`mattes` の `geometry` は `contact_top`、`x`、`y`、`radius`、`pictures` には `points` を含む。`decimal` フィルターは最大 6 桁に丸める。`require(条件, エラー)` は条件が偽なら変換を中断する。

生成には PATH 上の `cwebp` が必要。`--check` は、書き込みをせずに既存 WebP の形式、透過、バイト数、縦横比とメタデータを確認する。入力は PNG・JPEG・WebP。マットは 1 組につき最大 1,000 万画素、WebP は静止画のみ。終了コードは成功時 0、入出力や検証エラー時 1、引数エラー時 2。

JPEG はデコーダーによって色差の補間や丸めが異なる。別の処理系で生成した WebP との画素一致が必要な場合は、基準のデコード済み RGB を可逆の PNG で渡す。
