# dart-localized-routes

ルートの JSON と翻訳用 ARB から、Dart の列挙型とパンくず・タイトルの分岐を生成します。

`--input` には `id`、`label`（`namespace`、`key`）、`trail`（参照先 ID の配列）からなる配列を指定します。追加の分岐型は `variant` で指定します。`-` で標準入力を読みます。`--catalog` で ARB ファイルを列挙し、`--catalog-suffix` でファイル名から翻訳名前空間を区別します。翻訳キーは指定の名前空間を優先し、ほかに所有者が一つだけならその所有者を使います。

出力先、パッケージ、Dart の型名、関数名は `dart-localized-routes --help` で確認できます。`--formatter` と `--formatter-arg` を指定すると、出力を確定する前に Dart SDK などで整形します。成功は終了コード 0、入力・整形・出力エラーは 1、引数エラーは 2 です。
